# clingx 项目指南

**本文件是仓库内项目规则与说明的唯一落点。** 新增或修改规则写入 `AGENTS.md`；`CLAUDE.md` 只保留 `@AGENTS.md` 导入，不直接写规则。

## 项目定位

clingx 是 macOS 文件搜索工具 Cling 的独立、MIT 许可伴随工具：

- 不修改 `/Applications/Cling.app` 或 `cling-web.js`
- 不绕过、不破解、不伪造 Cling 的 Pro 授权
- 与 Low Tech Guys 无关，不使用其名称做背书
- 目标是覆盖四项相近能力：全盘索引搜索、`[内容]` 搜索、文件服务器、快捷筛选热键

核心（索引、搜索、内容、服务器、CLI、持久引擎）是 Rust 单二进制，crate 依赖是 `regex` 与 `fancy-regex`（另外链接系统 `libz` 做 zip DEFLATE 压缩）；菜单栏助手是 Swift（AppKit + Carbon 全局热键）；`clingx/` 下的 Python 实现是语义基准（oracle）与无 cargo 时的回退。

## 目录

- `rust/src/`：Rust 主实现
  - `query.rs` AST 与 Everything 风格语法（含 `case:`/`nocase:`、`startwith:`/`endwith:`、`unique:`、`empty:`、`attrib:`、正则快路径与 `fancy-regex` 回退）
  - `index.rs` 索引 v1/v2 构建、mmap 读取、统计；默认 `getattrlistbulk` + 目录分片并行扫描（`CLINGX_INDEX_KERNEL=legacy`/`CLINGX_INDEX_THREADS` 可回退/限额），重建时复用旧索引里无权限目录的子树、按变更路径增量更新（`update_paths`）
  - `search.rs` 过滤、评分、Top-K / All / offset 窗口收集、去重表缓存、并行扫描、`recent_files` 最近文件
  - `content.rs` Spotlight / 内置 Rust 深度内容搜索（多线程遍历 + 字面量大小写不敏感匹配，不依赖外部 `rg`），支持根目录/大小上限/glob 参数环境变量
  - `server.rs` 文件服务器（默认仅回环监听；fragment→Cookie/`X-Token` 认证；下载/zip 仅限索引内文件）；`zip.rs` DEFLATE zip（系统 `libz`）；`json.rs` JSON 转义与时间
  - `engine.rs` 持久搜索进程（stdin/stdout JSON lines，支持 `offset` 与 `recent`）
  - `watch.rs` FSEvents 索引监听守护进程（`clingx watch`：防抖、最小更新间隔、噪声目录过滤、按事件路径增量更新并在不安全时回退完整重建，stdout JSON 事件；`build-done` 带 `mode`）
  - `cli.rs` 命令行入口
- `helper/main.swift`：菜单栏热键助手（`ClingxEngineClient`、首次启动引导与完全磁盘访问权限入口、搜索面板、零文字 HUD、右键菜单、`RustIndexWatcher` 启动/消费 `clingx watch`、快速首屏索引、结果分页、登录项开关、本地诊断日志、VoiceOver/减少动态效果、`--ui-self-test`）
- `clingx/`：Python 参考实现；`tests/`：unittest 单元测试与 Rust/Python 对拍
- `bin/`：构建产物目录；`bin/clingx` 与 `bin/ClingXHelper` 是 gitignore 的产物，`bin/clingx-py` 是启动脚本
- `install.sh` / `uninstall.sh`：安装与卸载（链接到 `~/.local/bin`，配置在 `~/.config/clingx`；卸载保留索引、配置与诊断日志）
- `PRIVACY.md` / `SECURITY.md` / `CHANGELOG.md`：本机数据与零外发说明、威胁模型与安全报告方式、变更日志

## 构建与测试

要求 macOS 14+、Rust 工具链（`~/.cargo/bin/cargo`）、`swiftc`。Rust 的 `--deep` 与默认 Spotlight 模式都不需要 `rg`；只有 Python 参考实现/回退的 `--deep` 仍调用外部 `rg`（对拍 oracle）。

```bash
./rust/build.sh
./helper/build.sh
./install.sh

# 全量测试（当前 79 项 Python 测试 + 24 项 Rust 单元测试 + 5 项 helper 纯自检 + 9 项 UI 自检）
./bin/ClingXHelper --self-test
./bin/ClingXHelper --ui-self-test
python3 -m unittest discover -s tests -v
$HOME/.cargo/bin/cargo test --manifest-path rust/Cargo.toml
```

CI 配置在 `.github/workflows/ci.yml`：macOS runner 上运行 `cargo test`、Rust/helper 构建、`ClingXHelper --self-test`、`ClingXHelper --ui-self-test`、Python 全量测试与打包冒烟。

构建脚本必须保持**原子替换**（先写 `.new` 再 `mv -f`）：直接覆盖正在运行的 helper/engine 映射的可执行文件 inode 会导致进程被系统杀掉或签名失效。

打包双击安装/运行资产（生成到 `dist/`，不入库）：

```bash
./packaging/build_macos_app.sh
```

脚本会构建 `clingx.app`（菜单栏程序，内含 `Contents/Resources/clingx`、`filters.json` 与 App 图标），做 ad-hoc 签名，输出 `dist/clingx-vX.Y.Z-macos-arm64.dmg`（拖入 Applications）、`.pkg`（双击安装到 Applications）、`.zip` 与 `SHA256SUMS`。当前没有 Developer ID 证书：产物未公证，首次打开需要右键 → 打开或系统设置里放行；发布说明必须如实注明。

## 行为契约（修改时必须保持）

- **搜索 JSON**：`{"query","count","total","elapsedMs","results","warnings"?}`。`count` 是返回条数，`total` 是全部匹配数。`--all`（CLI）与 `"all": true`（engine）收集全部结果（同样应用 `offset`）；`--offset N`（CLI）/`"offset": N`（engine）/`search(..., offset=N)`（Python）跳过前 N 条并保持 `total` 为全部匹配数，offset 上限 1,000,000。
- **查询语义**：Rust 与 Python 必须同步修改，并由 `tests/test_parity.py` 对拍约束（包括结果顺序、`total`、警告、`--all`、`offset`、深度内容选项）。已支持 Everything 子集外的 `case:`/`nocase:`、`startwith:`、`endwith:`、`unique:`/`distinct:`、`empty:`、`attrib:`；`regex:` 先走 `regex`，遇环视/反向引用等回退 `fancy-regex`；仍未支持 `runcount:`/`nopath:`/`parent:`/`child:`/`depth:`/`len:` 并给警告。`case:` 的大小写语义必须同时覆盖名称/路径匹配与 SQL 预筛（`instr`/`substr`/`GLOB`/`name` 列）。
- **深度内容选项**：`CLINGX_DEEP_ROOTS`（`\x1e`/换行/冒号分隔）、`CLINGX_DEEP_MAX_SIZE`（默认 `64M`，`0`/`off`/`none`/`unlimited` 关闭）、`CLINGX_RG_ARGS`（`\x1e`/换行/shell 风格）；CLI 的 `--content-root`/`--deep-root`、`--max-size`/`--deep-max-size`、`--rg-arg` 在 `search` 与 `serve` 中都可用，任一项出现自动启用深度模式；显式 `in:`/`--content-root` 优先于环境变量根目录。Rust 内置深度搜索：多线程遍历根目录、不跟随符号链接、包含隐藏文件、不读 ignore 文件、跳过前 64 KB 含 NUL 的二进制文件与超过上限的文件、字面量大小写不敏感匹配（非 ASCII 常见字符做 Unicode 折叠）；`--rg-arg`/`CLINGX_RG_ARGS` 支持 `--glob`/`--iglob`/`-g`（含 `!` 排除）与 `--max-filesize`；`-l`/`-0`/`-i`/`-F`/`--hidden`/`--no-ignore`/`--no-messages`/`-a`/`--text` 按内置默认行为静默接受，其它参数忽略并向 stderr 提示。glob 语义与 rg 对齐：按顺序匹配、最后一个匹配的规则生效，单个 `*` 不跨越 `/`，`**` 可跨目录；`--max-filesize 0` 表示 0 字节上限；跳过二进制文件按“前 64 KB 含 NUL”判定。Python 参考实现仍调用 `rg`，由对拍测试约束两者在测试集上的语义一致（含 glob/max-size/env 选项）。
- **持久引擎**：`clingx engine` 从 stdin 逐行读 JSON（`search`/`recent`/`stats`/`ping`/`shutdown`），stdout 逐行响应；`search` 请求含 `query`、`limit`、`offset`、`deep`、`all`；`recent` 请求含 `limit`，返回同搜索 JSON 结构的最近修改文件（仅文件、按 mtime 降序、同 mtime 路径升序、过滤隐藏路径，`total == count`）。坏请求、缺索引、内部 panic 都只返回一行错误 JSON 而不退出。索引文件 stamp（dev/ino/len/mtime）变化时重开索引并清空去重表缓存；空闲默认 180 秒退出（`CLINGX_ENGINE_IDLE_SECS` 可覆盖，0 关闭）。
- **索引**：v2 头部 192 字节（v1 为 128 字节，仍需可读）；v2 头部保留字段 `[144..152)` 保存 FNV-1a 64 位校验和（0 表示旧索引，按 legacy 兼容读取）；布局变更要升版本并保留旧版读取或明确迁移路径。默认数据目录 `0700`、索引文件 `0600`（旧 `0644` 文件在打开/统计/重建时收紧），Rust 与 Python 一致；`CLINGX_DB` 指向外部路径时只收紧文件本身。`clingx index verify [--db PATH] [--json]` 做结构校验 + 校验和检查（Python 用 SQLite `PRAGMA integrity_check`），损坏返回非零退出码。索引路径可用 `CLINGX_DB` 覆盖，默认 `~/Library/Application Support/clingx/index.bin`。重建前打开旧索引；遇到权限拒绝（EACCES/EPERM）的目录时复制旧索引对应路径前缀下的条目，单条目元数据读取失败时回退旧条目，避免无完全磁盘访问权限时自动刷新抹掉受保护目录。Rust 与 Python 参考实现都要遵守。`built_at` 两端都输出 UTC `YYYY-MM-DDTHH:MM:SSZ`。Rust 打开 mmap 索引时必须校验计数（`files + dirs == count`）、各段边界、名称/路径偏移表单调且不越界、名称/路径文本为有效 UTF-8；损坏或截断索引返回错误，不能触发未定义行为或崩溃。Rust 扫描默认用 `getattrlistbulk` 批量读取 + 目录分片并行（默认 ≤8 线程），失败逐目录回退 `std::fs`；必须保持不跟随符号链接、不跨设备、跳过路径、旧子树复用语义；`CLINGX_INDEX_KERNEL=legacy` 保留旧单线程实现作为回退/基准，`CLINGX_INDEX_THREADS` 覆盖线程数。增量更新（Rust `index::update_paths`）必须产生与完整 `build` 相同排序/格式/roots/元数据的索引，覆盖文件增删改、目录新建/删除/重命名（同一批事件顺序无关）、目录与文件互相替换，并刷新祖先目录元数据；根路径事件、旧索引缺失或根集合不一致、非 `NotFound` 元数据错误、不在旧索引且不在同一批新建目录里的非根父目录链、超过 4,096 条变更路径时返回 `NeedFull` 由 watcher 回退完整重建。watcher 传给 `update_paths` 的路径必须映射回索引使用的根路径前缀（处理 `/private/tmp` 与 `/tmp` 等规范路径差异）。
- **Helper 搜索路径**：普通查询走持久 engine（失败重试一次，不可用回退一次性 CLI）；`[词]` / `content:` 等可能耗时的内容查询直接走一次性 CLI，避免阻塞引擎队列。隐藏面板或退出时取消在途搜索并关闭引擎管道。分页继续查询也走 engine（内容查询走 CLI），请求带 `offset` 与每页条数（默认 1,000）。空查询（打开面板、清空、构建完成）走 engine `recent`（`limit: 200`），引擎不可用时回退一次性 CLI 的 `dm:thisweek`；`currentSearchAll=true` 避免触发 auto-all/分页。
- **搜索框编辑快捷键**：面板是无 `Edit` 菜单的 `LSUIElement` 应用，`SearchPanel.performKeyEquivalent` 必须显式把 ⌘V / ⌘X / ⌘A / ⌘Z / ⇧⌘Z 以及有文本选区时的 ⌘C 转发给 field editor（`NSText` action），否则粘贴等标准编辑快捷键无响应；搜索框无文本选区时 ⌘C 仍复制所选结果路径，⌘R 仍在访达中显示。不得为此新增文字按钮或破坏零文字界面。
- **索引自动刷新**：由 Rust `clingx watch` 守护进程负责（helper 用 `RustIndexWatcher` 启动/停止并消费其 stdout JSON 行：`watch-ready` / `build-start` / `build-done` / `error`；事件形状：`watch-ready{roots,ignored}`、`build-start{roots}`、`build-done{ok:true,files,dirs,durationMs,mode:"incremental"|"full",db}`、`build-done{ok:false,error}`、`error{message}`）。用 CoreServices `FSEventStream`（FileEvents | NoDefer | WatchRoot，延迟 2 秒）监听索引根目录；忽略索引数据库目录、临时目录和扫描跳过的目录（`/System/Volumes`、`/Volumes`、`/dev`、`/private/var/folders`、`/private/tmp`），以及噪声目录（`~/Library/Caches`、`Logs`、`Application Support`、`Containers`、`Group Containers`、`Developer`、`HTTPStorages`、`WebKit`、`Metadata`、`Safari`、`/Library/Caches`、`/Library/Logs`、`/private/var/log`、`/private/var/db`、`/private/var/tmp`）；路径规范化为 `/private/...` 后比较，若索引根显式位于这些目录下则保留监听。最后一次相关事件后静默 5 秒防抖再更新，两次更新至少间隔 30 秒；构建期间到达的事件会排队并在完成后再次触发。watcher 收集相关规范路径并映射回索引根路径去重后（最多 4,096 条；`MustScanSubDirs` 或无路径的必须扫描事件强制全量），优先调用 `index::update_paths` 做增量更新；返回 `NeedFull` 或失败时回退完整 `index::build`。根目录事件、旧索引缺失或根集合不一致、未知父目录链、非 `NotFound` 元数据错误、单批超过 4,096 条路径都会回退完整重建。helper 必须把 `index stats --json` 返回的 `roots` 原样传给 `watch --root`（不筛选存在性、不以家目录替换；watcher 未收到时读索引头部的 roots），否则会丢失自定义索引根目录。watcher 只监听其中当前存在的根；若一个都不存在则输出 `error` 并退出（不监听家目录兜底）。部分根缺失时仍可对存在的根做增量更新并保留缺失根的旧条目与 roots 头；需要回退完整重建但存在缺失根时返回 `build-done{ok:false}` 错误而不覆盖索引。数据库目录默认忽略；若显式监听根位于数据库目录内或就是数据库目录，则只忽略数据库文件本身与 `.index-*.tmp` 临时文件。遇到 `MustScanSubDirs`/`UserDropped`/`KernelDropped`/`EventIdsWrapped`/`RootChanged` 标记时强制全量重建（即使路径被忽略），事件路径先规范化为 `/private/...` 判忽略再映射回索引根路径。菜单项「索引变化时自动刷新」（`UserDefaults` key `clingx.autoRefresh`，默认开启）可关闭；helper 在显式构建前后停止/重启 watcher 以抑制回声。
- **索引快速首屏**：索引不存在且 helper 触发构建（app 首次自动构建、空状态按钮）时，`startBuild(quickFirst: true)` 先只索引 `~/Desktop`、`~/Documents`、`~/Downloads`、`~/Applications`、`/Applications` 中存在的目录（写入同一个索引文件，`stats.roots` 暂时是这些目录），完成后立即刷新 recent/当前查询；随后 `startBuild(quickFirst: false, useSavedRoots: false)` 不带 `--root` 重建全盘默认 roots，并把完整索引原子替换；无法快速扫描时退回直接全盘构建。后续自动刷新应使用完整索引的 `roots`，不要在快速阶段同步 watcher。
- **结果分页**：helper 先取 200 条并显示总数；匹配 ≤5,000 时 120 ms 空闲后自动拉全；>5,000 时滚动到列表底部前 80 行内按每页 1,000 条、通过 `offset` 自动加载下一页；5,001–50,000 仍可点向下圆圈图标一次展开全部；>50,000 不提供一次展开，只按页加载。HUD 始终显示 `已载入/总数`，不能在输入时一次性把数十万条结果（上百 MB JSON）拉进界面。
- **App 双击模式**：`clingx.app` 是 `LSUIElement` 菜单栏程序。`resolveClingxBinary()` 在 `CLINGX_BIN` 之后优先检查 `Bundle.main.resourceURL/clingx`；首次启动从 `Resources/filters.json` 创建 `~/.config/clingx/filters.json`，显示一次性引导，自动打开搜索面板；`refreshStatsSync/Async` 完成后由 `maybeAutoBuild()` 在索引缺失时自动触发 `startBuild(quickFirst: true)`；再次双击走 `applicationShouldHandleReopen` 打开已有面板。菜单提供「登录时启动」开关（仅 app bundle 内显示，`SMAppService.mainApp` 注册/注销/打开系统设置）；开发用裸二进制不受这些 app-bundle 分支影响（但可用 `--onboarding`/`CLINGX_ONBOARDING=1` 强制引导）。
- **零文字界面（硬约束）**：搜索面板不出现占位提示、说明句、状态文案、文字按钮、Tooltip、示例 chips 或引导弹窗。操作意图只用空间布局、SF Symbols 图标、数字和即时微交互（悬停、转圈、对勾、警告图标）表达。例外：文件名/路径/大小/时间等结果数据，以及 macOS 标准右键菜单和菜单栏菜单文字；不可见的辅助功能标签允许。不要重新引入解释性文字，除非用户明确要求。
- **首次启动引导**：用户明确要求的一次性教学，允许在 `clingx.app` 首次启动时用 `NSAlert` sheet 显示标题/使用步骤/当前输入热键/完全磁盘访问权限提示，以及「开始使用」「打开系统设置」按钮；确认后写入 `UserDefaults` key `clingx.onboardingSeen`。引导关闭前不触发自动构建（避免首次 TCC 权限弹窗与引导重叠）；关闭后 app bundle 才启用 `autoBuildIfMissing`。仅引导例外，主面板在引导关闭后仍恢复零文字。开发/测试可用 `--onboarding` 或 `CLINGX_ONBOARDING=1` 强制显示（不写 seen），`--no-onboarding` 关闭。菜单提供「完全磁盘访问权限…」打开系统设置对应面板。
- **右键菜单**：标准 macOS 菜单项文字保留（HIG/辅助功能），可附 SF Symbols；多选时对全部选中项生效。
- **文件服务器**：只允许本机回环地址（`127.0.0.1` / `::1` / `localhost`）；CLI/Python 默认 `127.0.0.1`，非回环 `--host` 必须被 Rust 与 Python 拒绝（`serve` 启动报错退出，`create_server` 抛 `ValueError`），不再支持或提示 `--host 0.0.0.0` 局域网暴露；启动时只打印实际回环地址。Rust 限制 64 个并发连接，Python handler 设置 15 秒读超时。访问令牌只能通过 `X-Token` 请求头或 `clingx_token` HttpOnly Cookie 提交，不再接受 `?token=` 查询参数；`GET /?token=…` 只返回 200 静态页面且不设 Cookie，需要认证的 `/api/search`、`/download`、`/api/zip` 及 `POST /api/auth` 使用查询参数令牌返回 403；首页 `/` 是静态页面（不含令牌/数据），URL fragment `#token=…` 由页面脚本读取后清除，再 `POST /api/auth`（需 `X-Token`，成功写 `Set-Cookie`）写入 Cookie。`/download` 与 `/api/zip` 只允许索引中登记过的普通文件（路径规范化/解析符号链接后与索引条目比对）：索引外 403、不存在 404、索引缺失 500。解析时拒绝符号链接替换（索引根自身/之下的任何目录组件以及最终文件都不能是符号链接），Rust 用 `O_NOFOLLOW` 打开并校验普通文件，Python 同样 `O_NOFOLLOW` + `fstat` 校验，防止建索引后把路径替换成符号链接读取索引外文件。Rust 与 Python 参考实现行为一致。
- **文件服务器 zip**：Rust 版通过系统 `libz` 的原始 deflate（windowBits -15、level 1）写入 method 8 的 zip；Python 版用标准库 DEFLATE；两端服务端测试都断言 `ZIP_DEFLATED`。
- **完全本地、零外发**：运行时不得发起任何出站网络请求；不包含遥测、崩溃上报、自动更新或手动更新检查。helper 不链接 `URLSession`/`NSURLConnection`，Rust/Python 运行时代码不包含 HTTP 客户端调用；`tests/test_clingx.py` 的 `PrivacyTests` 做源码级回归约束（hits 关键词即失败）。诊断日志只写本地 `~/Library/Logs/clingx/helper.log`（目录 `0700`、文件 `0600`、1 MiB 轮转），菜单项「打开诊断日志」打开该文件；日志不记录查询词全文、文件内容、令牌或剪贴板内容，不上传。`PRIVACY.md` 与 `SECURITY.md` 描述本机数据与威胁模型，行为变化时同步更新。
- **无障碍与 UI 自检**：搜索结果单元格、结果表、清空按钮和空状态图标提供不可见辅助功能标签；搜索完成/无结果/错误/复制/访达显示用 `NSAccessibility.post` 发送 VoiceOver 公告；`NSWorkspace.shared.accessibilityDisplayShouldReduceMotion` 为真时面板显示/隐藏不做动画。`--ui-self-test` 用合成 `NSEvent` 验证 ⌘A/⌘C/⌘V/⌘X 并恢复系统剪贴板，验证辅助功能标签，纳入 CI。

## 工程约定

- 修改查询、索引布局、JSON 协议或搜索语义时，同时检查 `rust/`、`clingx/`（裁判/回退）与测试；不要只改一边。
- 不提交 `bin/clingx`、`bin/ClingXHelper`、`rust/target/`、`__pycache__/`、`.DS_Store` 或本机索引/样本数据。
- 不把本机用户路径、邮箱、令牌、索引数据或私有样本写进仓库、发布说明或 release 资产。
- 版本号保持一致：`rust/Cargo.toml` 与 `clingx/__init__.py` 的 `version`/`__version__` 同步。
- UI/交互改动要做对抗式验证：优先窗口截图 + OCR，程序化点击/粘贴板/菜单检查；系统未授予辅助功能权限时不要声称完成了物理鼠标注入验证。
- helper 新增纯函数逻辑时放进 `--self-test`（CI 运行）；交互/快捷键/无障碍改动要补 `--ui-self-test`；Rust 新增索引/监听/内容逻辑要加 `cargo test` 单元测试；新规则或契约变化同步更新本文件、`README.md`、`PRIVACY.md`/`SECURITY.md` 与 `CHANGELOG.md`。
- 所有新规则写入本文件（`AGENTS.md`），不要直接改 `CLAUDE.md`。

## 发布流程

1. 同步版本号（`rust/Cargo.toml`、`clingx/__init__.py`）和 `README.md`。版本号遵循 SemVer，补丁号不能带前导零（`0.4.01` 会被 Cargo 拒绝，应使用 `0.4.1`）；`CLINGX_VERSION` 仅用于临时覆盖打包显示版本，正式发布必须让 Cargo、Python、tag 与资产文件名一致。
2. 运行 Rust + Python 全量测试与构建。
3. 运行 `./packaging/build_macos_app.sh`，验证 `clingx.app` 可启动、内置 `Resources/clingx` 可被 helper 调用、`codesign --verify --deep --strict` 通过、DMG 内是 app + Applications 符号链接、PKG 展开后 app 签名有效。
4. 更新 `README.md` 中的变更/安装说明；确认没有私有信息、`dist/`、构建产物进仓库。
5. 提交并推送，创建并推送标签 `vX.Y.Z`。
6. 用 `gh release create vX.Y.Z --title vX.Y.Z --notes-file … dist/clingx-vX.Y.Z-macos-arm64.dmg dist/clingx-vX.Y.Z-macos-arm64.pkg dist/clingx-vX.Y.Z-macos-arm64.zip dist/SHA256SUMS` 发布；说明中注明 macOS arm64、ad-hoc 签名、未公证，以及首次打开的系统放行步骤。
