# clingx — Cling 的伴随扩展

[Cling](https://lowtechguys.com/cling) 是 macOS 文件搜索工具，部分能力属于 Pro。clingx 是一个独立的开源伴随工具：**不修改 Cling.app，不改动也不绕过它的授权校验**，用 macOS 公开接口实现与四项 Pro 能力相近的效果。

核心（索引、搜索、内容过滤、文件服务器、命令行）用 **Rust** 重写为单个自包含二进制（只依赖 `regex` 和 `fancy-regex` 两个正则 crate，以及系统自带的 `libz`，全部静态/系统链接进二进制）；菜单栏热键助手保持 **Swift**；Python 版本保留为参考实现，用来做对拍测试（也作为没有 cargo 时的回退）。

| Cling Pro 里的能力 | clingx 的对应实现 | 做法 |
|---|---|---|
| Everything 风格全盘索引 | `clingx index build` / `clingx search` | 单文件紧凑二进制索引（mmap、按路径排序，含修改/访问/创建时间，1.57M 条 ~262 MB） |
| Content search `[text]` | 查询里的 `[词]` | 默认走 Spotlight（`mdfind`）；`--deep` 用内置 Rust 遍历 + 字面量搜索（不依赖 `rg`），根目录/大小上限/glob 参数可通过 CLI 或环境变量调整 |
| File server | `clingx serve` | 网页搜索、单文件下载、多选打包 DEFLATE zip；默认只监听本机 `127.0.0.1`，随机令牌通过 URL fragment 换 HttpOnly Cookie |
| Quick Filters | `clingx-helper` | 菜单栏常驻，全局热键打开搜索面板（输入即搜）；回车打开、⌘R 在访达中显示、⌘C 复制路径；支持索引变化自动刷新 |

不在范围内：Cling 界面内的 Folder/Volume Filters、Scripts、System/Root scopes 等其它 Pro 功能。Cling 自身被 Pro 锁住的原生功能仍需要在 Cling 内购买授权；clingx 与 Low Tech Guys 无关，也没有得到其背书。

## 安装

### 双击安装（推荐，普通用户）

1. 打开 [Releases](https://github.com/Yxuan18/clingx/releases/latest)。
2. 任选一种安装方式：
   - **拖入安装**：下载最新 Release 对应的 `clingx-vX.Y.Z-macos-arm64.dmg`，双击打开，把 `clingx` 拖到 `Applications`。
   - **安装包**：下载最新 Release 对应的 `clingx-vX.Y.Z-macos-arm64.pkg`，双击并按提示安装到 `Applications`。
3. 在「应用程序」里双击 `clingx`。首次启动会自动：
   - 创建默认热键配置 `~/.config/clingx/filters.json`
   - 显示一次性引导教学（如何输入搜索、常用快捷键、菜单栏入口和完全磁盘访问权限）
   - 打开搜索面板；引导关闭后若还没有索引，先快速建立个人目录快照，随后在后台完成全盘索引（期间面板右下角转圈）
   - 之后由 Rust `clingx watch` 守护进程监听索引根目录变化：文件增删改、目录新建/删除/重命名后静默 5 秒按变更路径增量更新索引（必要时自动回退完整重建），两次更新至少间隔 30 秒，并忽略缓存/日志/容器等噪声目录（菜单里的「索引变化时自动刷新」可关闭）
4. 菜单栏出现放大镜图标；关闭面板后程序仍在后台待命，按 `Option+Space` 呼出搜索。

> 预构建包为 ad-hoc 签名、未公证。若系统提示「无法打开」或「未验证开发者」：在 Finder 中右键 `clingx` → 打开 → 再点「打开」，或到「系统设置 → 隐私与安全性」点「仍要打开」。目前只提供 macOS arm64（Apple Silicon）构建，暂无 universal/Intel 二进制。
>
> 要索引或更新 `~/Library` 等受保护目录，到「系统设置 → 隐私与安全性 → 完全磁盘访问权限」勾选 `clingx`（从源码直接运行 `clingx-helper` 时勾选 `ClingXHelper`）；菜单栏里也有「完全磁盘访问权限…」入口，首次引导里可直接打开系统设置。没有完全磁盘访问权限时，重建索引会保留旧索引里该受保护目录的已有条目，但看不到其中的新增或改动。

### 源码安装（开发者）

要求：

- macOS 14+
- [Rust 工具链](https://rustup.rs)（`cargo`，用来编译核心；`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`，装完执行 `. "$HOME/.cargo/env"`）
- Swift 工具链（`swiftc`，随 Xcode Command Line Tools 提供，用来编译热键助手）
- Python 3.10+ 仅用于参考实现与对拍测试；没有 cargo 时会回退到 Python 版 CLI
- 内容搜索默认的 Spotlight 模式和 Rust `--deep` 模式都不再需要外部工具；只有 Python 参考实现/回退的 `--deep` 仍调用 [ripgrep](https://github.com/BurntSushi/ripgrep)（`brew install ripgrep`）作为对拍 oracle

```bash
git clone https://github.com/Yxuan18/clingx.git clingx
cd clingx
./install.sh
```

`install.sh` 会：

1. 用 `cargo build --release` 编译 Rust 核心，复制到 `bin/clingx`（没有 cargo 且没有已构建二进制时，回退到 `bin/clingx-py`）
2. 必要时用 `swiftc` 编译热键助手 `bin/ClingXHelper`
3. 在 `~/.local/bin` 建立 `clingx`、`clingx-helper` 两个符号链接
4. 若 `~/.config/clingx/filters.json` 不存在，从 `examples/filters.json` 复制一份

确保 `~/.local/bin` 在 `PATH` 里（例如在 `~/.zshrc` 中加入 `export PATH="$HOME/.local/bin:$PATH"`），然后打开新终端。

打包双击安装资产（DMG / PKG / ZIP，输出到 `dist/`）：

```bash
./packaging/build_macos_app.sh
```

## 使用

### 1. 全盘索引

```bash
clingx index build     # 扫描并重建索引
clingx index stats     # 查看文件数、大小、构建时间
clingx index stats --json   # 同上，输出 JSON（热键助手用它显示索引状态）
```

- 数据位置：`~/Library/Application Support/clingx/index.bin`，可用 `--db` 或环境变量 `CLINGX_DB` 改到别处（Python 参考实现用 `index.sqlite`）
- 索引格式（v2）：单一紧凑二进制文件，条目按路径字节序排序；名称、路径、`is_dir`、`size`、`mtime`、`atime`、`btime` 分区存储，读取时整文件 `mmap`，无需 SQLite。旧版 v1 索引仍可读取，只是查 `dc:`/`da:` 时提示重建
- 扫描规则：不跟随符号链接；不跨文件系统边界；跳过 `/System/Volumes`、`/Volumes` 本身、`/dev`、`/private/var/folders`；`/Volumes` 下跳过指向启动卷的假卷和 `Recovery`
- 扫描内核：Rust 用 `getattrlistbulk` 一次系统调用批量取回目录项与元数据，并按目录分片并行遍历（默认最多 8 线程）；个别目录不支持或解析异常时逐目录回退到 `std::fs::read_dir` + `metadata`。设置 `CLINGX_INDEX_KERNEL=legacy` 可回到旧的单线程遍历，`CLINGX_INDEX_THREADS=N` 可限制线程数
- 索引先写临时文件、完成后原子替换，搜索不会读到半成品；重建时没有权限读取的目录会复用旧索引里该目录的条目，避免自动刷新悄悄丢掉 `~/Library` 等受保护位置
- 首次启动或索引不存在时，热键助手先只索引 `~/Desktop`、`~/Documents`、`~/Downloads`、`~/Applications` 和 `/Applications`，生成可立即搜索的快照（本机实测 196,348 个文件约 0.43 秒），随后在后台换成全盘索引；构建期间快速快照继续服务搜索，完成后原子替换并刷新当前查询/最近文件
- 索引自动刷新由 Rust `clingx watch` 守护进程负责（helper 只负责启停和读取 JSON 事件）：`FSEventStream`（FileEvents | NoDefer | WatchRoot，2 秒延迟）+ 5 秒防抖 + 30 秒最小更新间隔；忽略索引数据库目录、临时/跳过目录以及 `~/Library/Caches`、`Logs`、`Application Support`、`Containers`、`Group Containers`、`HTTPStorages`、`WebKit`、`Metadata`、`Safari`、`/Library/Caches`、`/Library/Logs`、`/private/var/log`、`/private/var/db`、`/private/var/tmp` 等噪声目录（若显式索引根位于其中则保留监听）；helper 把 `stats.roots` 原样作为 `--root` 传入（不筛选存在性、不以家目录替换）；watcher 只监听当前存在的根，一个都不存在时输出错误并退出。部分根未挂载时仍对存在的根做增量更新并保留缺失根的旧条目与 roots 头；需要完整重建但存在缺失根时报错而不覆盖索引。数据库目录默认忽略；若显式监听根位于数据库目录内或就是数据库目录，则只忽略数据库文件与 `.index-*.tmp` 临时文件。构建期间到达的事件会在完成后再次防抖触发，不会丢失。默认按事件路径做增量更新：单个文件增删改只重扫所在目录、新建/改名目录重扫整棵新子树、删除目录移除旧子树并刷新祖先目录元数据，写回时仍原子替换整个索引文件；根目录事件、旧索引缺失/根集合不一致、FSEvents 要求必须扫描、非 `NotFound` 元数据错误、未知父目录链或一批超过 4,096 个路径时自动回退完整重建。`build-done` JSON 事件带 `"mode":"incremental"` 或 `"mode":"full"`，事件形状为 `watch-ready{roots,ignored}`、`build-start{roots}`、`build-done{ok,files,dirs,durationMs,mode,db}`/`build-done{ok:false,error}`、`error{message}`；两次更新之间索引仍是快照
- 本机实测（Apple Silicon）：1,229,585 个文件 + 337,902 个文件夹，全盘构建约 6.8 秒（旧单线程实现约 15.4 秒，随机器和磁盘状态变化），索引约 262 MB（Python + SQLite 版约 540 MB）
- 无权限读取的目录在首次构建时会被跳过；之后重建会复用旧索引里的子树。要覆盖并持续更新 `~/Library` 等受保护位置，给终端（或运行 clingx 的程序）授予 **系统设置 → 隐私与安全性 → 完全磁盘访问权限**

### 2. 搜索

```bash
clingx search report
clingx search 'CVE-2026 .pcap SEC/'
clingx search 'report|budget .pdf in:downloads'
clingx search 'size:>10mb dm:today'
clingx search '[预算 2026]' -n 50 --json
```

查询语法兼容 Windows Everything 的常用写法（全部大小写不敏感）：

| 写法 | 含义 |
|---|---|
| `foo bar` | 名称同时包含 `foo` 和 `bar`（空格 = AND） |
| `foo\|bar` | `foo` 或 `bar`（OR，优先级低于空格） |
| `!foo`、`!<foo bar>` | 排除匹配 `foo` 的项，或排除整个分组 |
| `<foo bar>` | 分组（只有 `< >` 是分组符；`()` 是普通字符） |
| `"foo bar"` | 名称字面包含 `foo bar`（引号内不解析通配符和函数） |
| `*.pcap`、`CVE-2026-????.pcap` | 含 `*` / `?` 时整名通配：`*` 任意串，`?` 单个字符 |
| `CVE-2026` | 普通词 = 名称子串匹配 |
| `SEC/`、`SEC\`、`path:SEC` | 词里含 `/` 或 `\`（或 `path:` 函数）= 完整路径子串匹配；`path:*/SEC/*.pcap` 整路径通配 |
| `ext:pcap`、`ext:pdf;jpg;docx` | 精确扩展名（分号分隔，忽略前导点） |
| `file:` / `file:*.pdf` | 只看文件；带参数时同时按该参数匹配 |
| `folder:` / `folder:proj` | 只看文件夹；带参数时同时按该参数匹配 |
| `type:file` / `type:folder` | 按类型过滤 |
| `size:>10mb`、`size:<=500kb`、`size:10kb..20kb` | 按文件大小（b/kb/mb/gb/tb，1024 进制） |
| `dm:today`、`dm:>2026-01-01`、`dm:2026-01` | 按修改时间：`today` `yesterday` `thisweek` `lastweek` `thismonth` `lastmonth` `thisyear` `lastyear`，或 `YYYY-MM-DD` / `YYYY-MM` / `YYYY`（本地时区，周从周一开始） |
| `dc:today`、`dc:>=2026-01-01`、`da:today` | 按创建时间（`dc:` / `datecreated:`）或访问时间（`da:` / `dateaccessed:`），写法与 `dm:` 相同 |
| `regex:^cve-\d{4}\.pcap$`、`regex:"^(a\|b)\.pdf$"`、`regex:(?<=note)2026` | 正则匹配（大小写不敏感）；模式里含 `/` 时匹配完整路径，否则匹配文件名。优先用 Rust `regex` 快路径，含环视/反向引用等不支持的构造时自动回退到 `fancy-regex`（较慢）；模式含空格、`\|`、`<`、`>` 时用引号包住 |
| `dupe:`、`dupe:name`、`dupe:size`、`sizedupe:` | 重复文件：默认同名（忽略大小写）+ 同大小 + 修改时间同一秒；`dupe:name` 只看同名，`dupe:size`（或 `sizedupe:`）只看同大小；目录不参与，重复判定是全索引范围的（`in:` 等条件只过滤结果） |
| `wfn:report_2026.pdf`、`wfn:*.pcap` | 整文件名匹配（大小写不敏感） |
| `case:foo`、`nocase:foo` | 大小写敏感/不敏感匹配；`case:` 可组合子函数，如 `case:startwith:Start`、`case:regex:^Report`；默认全部不敏感 |
| `startwith:foo`、`endwith:.pdf` | 名称前缀/后缀匹配（受 `case:` 影响） |
| `unique:`、`unique:name`、`unique:size` | 与 `dupe:` 相反：全索引里唯一的文件（默认同名+同大小+同秒，`unique:name` 只看同名，`unique:size` 只看同大小）；别名 `distinct:` |
| `empty:` | 空文件（0 字节）或没有任何子项的空文件夹（按索引里的条目判断） |
| `attrib:h`、`attrib:d`、`attrib:!h`、`attrib:-d` | 按隐藏/目录属性过滤：`h` 隐藏（路径任一段以 `.` 开头，`..` 除外），`d` 目录，`!` 或 `-` 取反，可组合如 `attrib:hd`、`attrib:!h,d` |
| `[alpha beta]`、`[a \| b]`、`[!old]`、`content:term` | clingx 扩展：文件内容过滤（默认 Spotlight，`--deep` 用内置 Rust 搜索） |
| `in:downloads`、`in:/path`、`in:"/带空格的路径"` | clingx 扩展：限定目录；别名 `downloads` `desktop` `documents` `pictures` `music` `movies` `home` `applications` `library`；多个用逗号分隔（任一命中） |
| `fuzzy:clg` | clingx 扩展：子序列模糊匹配（`clinging-guide` 可被 `clg` 命中） |
| `'foo` | clingx 扩展：名称字面包含 `foo`（不解析通配符） |

- 默认是 Everything 风格的子串匹配，不做子序列模糊匹配；需要模糊匹配时写 `fuzzy:词`
- `.pdf` 按 Everything 语义是名称子串（也会匹配 `a.pdf.bak`）；要限定扩展名请用 `ext:pdf` 或 `*.pdf`
- 通配路径模式若不以 `/`、`*`、`?` 开头，会自动补 `*` 前缀（`SEC/*.pcap` 与 `*/SEC/*.pcap` 都能匹配完整路径）
- 优先级：`!` > 空格（AND）> `\|`（OR）；用 `<...>` 显式分组，例如 `report <budget|draft>`
- 仍未支持的 Everything 函数：`runcount:`、`nopath:`、`parent:`、`child:`、`depth:`、`len:` 等——使用时会给出提示（CLI stderr、JSON `warnings`、热键助手右下角橙色警告图标）并返回空结果，不会静默改变语义
- `dc:`/`da:`、`empty:`、`dupe:`/`unique:` 都基于索引快照：时间是建索引那一刻的值，之后读文件改变的 atime 不会被记录；`empty:` 按索引里是否有子项判断；旧版 v1 索引缺少创建/访问时间字段，查询会给出重建提示并返回空结果
- `regex:` 优先走 `regex` crate 快路径（全盘 1.2M 条约 17–21 ms）；环视、反向引用等 `regex` 不支持的构造会回退到 `fancy-regex`（较慢，视模式而定）；非法模式给解析警告并返回空结果。Python 参考实现用同一套语义对拍
- `dupe:` 的重复表按需构建：扁平开放寻址表的槽位打包为 u32（直接比较索引里的名称，不再为每个文件分配字符串；2^21 槽位约 8 MB/张）。单次 CLI 每次查询重建：`dupe:size` 约 22 ms、`dupe:name` 约 34 ms、默认 `dupe:` 约 44 ms（Rust 内部计时，全盘 120 万文件）；持久引擎命中缓存后约 13–15 ms（helper 端到端约 21 ms）；全盘同名同大小同秒的文件都会被标出
- 内容搜索默认用 Spotlight（`mdfind`），速度快，但只覆盖已进入 Spotlight 索引的文稿；`--deep` 改用内置 Rust 多线程遍历 + 字面量、大小写不敏感匹配（不跟随符号链接、包含隐藏文件、不读 ignore 文件、跳过二进制文件），未写 `in:` 时只搜个人目录（`~`），单文件上限 64 MB；不再依赖外部 `rg`
- 深度内容搜索的可调项（任何一项出现都会自动启用深度模式）：
  - CLI：`--content-root DIR`（可重复，指定搜索根目录）、`--max-size SIZE`（如 `128M`，`0`/`off`/`none`/`unlimited` 关闭上限）、`--rg-arg ARG`（可重复，兼容 ripgrep 风格参数；Rust 内置实现支持 `--glob`/`--iglob`/`-g` 的包含与 `!` 排除模式，以及 `--max-filesize`；`-l`/`-0`/`-i`/`-F`/`--hidden`/`--no-ignore`/`--no-messages`/`-a`/`--text` 按默认行为接受，其它参数会忽略并在 stderr 提示，例如 `--rg-arg --glob --rg-arg '*.md'`）；别名 `--deep-root`、`--deep-max-size`；`serve` 也接受这些选项
  - 环境变量：`CLINGX_DEEP_ROOTS`（多个根目录用换行、冒号或 `\x1e` 分隔）、`CLINGX_DEEP_MAX_SIZE`、`CLINGX_RG_ARGS`（用换行、`\x1e` 或 shell 风格引号分隔）；显式 `in:`/`--content-root` 优先于 `CLINGX_DEEP_ROOTS`
- 排序：匹配得分（完全等于 → 前缀 → 包含 → 通配 → 模糊）→ 路径层级（个人目录里的可见文件 → 其它可见位置 → 隐藏目录和 `~/Library` 等应用数据）→ 名称长度 → 路径
- 输出：默认每行一个路径；`--json` 输出 `{"query","count","total","elapsedMs","results":[{"path","name","is_dir","size","mtime"}],"warnings"?}`；`count` 是本次返回的条数，`total` 是匹配总数
- 默认最多 200 条，`-n` 调整；`--offset N` 跳过前 N 条做分页（同时用于持久引擎和 helper）；`--all` 不截断，返回全部匹配项（`count == total`）
- 热键助手的空查询首屏直接显示索引里最近修改的文件（按 mtime 降序、过滤隐藏文件），打开面板或清空搜索框就能看到可操作的真实结果；输入后立即切换为对应查询
- 本机实测（Rust CLI，含进程启动）：`version` 2.9 ms；`in:downloads .pdf` 4.0 ms；`CVE-2026 .pcap SEC/` 4.6 ms；`readme` 5.3 ms；`*.pcap SEC/` 7.7 ms；`dc:today` / `da:today` 约 4–7 ms；`regex:.*\.rs$` 约 18 ms；`dupe:size .pdf in:~/SEC` 约 20 ms；`--deep` 小目录 7–16 ms；Spotlight 内容查询由 `mdfind` 决定，约 0.4–0.5 秒
- 持久引擎热查询（helper 内实测，含 IPC 到主线程回调）：`in:downloads .pdf` 0.5 ms；`readme` 约 5 ms；`regex:.*\.rs$` 约 21 ms；`dupe:size` 冷启动约 39 ms、`dupe:` 缓存命中约 21 ms；内容查询 `[alpha]` 路由到一次性 CLI（`mdfind` 约 0.57 秒），不阻塞引擎

### 3. 文件服务器

```bash
clingx serve                        # 仅监听 127.0.0.1:8765，随机令牌
clingx serve --port 9000 --token s3cret
```

文件服务器只支持本机回环地址（`127.0.0.1` / `::1` / `localhost`）；非回环 `--host`（例如 `0.0.0.0`）会被拒绝，不会暴露到局域网。启动后会打印带 `#token=…` 的本机首页地址；浏览器打开首页即可搜索、下载文件、勾选多个文件打包成 zip 下载。

- 访问令牌不再放在 URL 查询参数里：首页地址把令牌放在不发送给服务器的 URL fragment（`#token=…`），页面脚本读取后立即从地址栏抹掉，再 `POST /api/auth`（需 `X-Token`，成功写 `Set-Cookie`）换成 `HttpOnly; SameSite=Lax` Cookie；API 客户端用 `X-Token` 请求头或 Cookie。旧的 `?token=…` 查询参数对 `/api/search`、`/download`、`/api/zip` 和 `POST /api/auth` 返回 403；`GET /?token=…` 始终返回 200 静态页面但不设 Cookie；默认每次启动随机生成令牌
- 接口：`GET /healthz`、`GET /`（静态页面，不含数据与令牌）、`POST /api/auth`、`GET /api/search?q=&n=`、`GET /download?path=`、`POST /api/zip`（请求体 `{"paths":[...]}`）
- `/download` 与 `/api/zip` 只允许索引里登记过的普通文件（路径先规范化/解析符号链接再与索引条目比对）：参数非法/空路径返回 400，文件不存在返回 404，索引外文件返回 403，索引缺失返回 500（`/api/zip` 对每个路径做同样校验）。索引根自身、根之下任一目录组件或最终文件被替换成符号链接时返回 403；打开文件用 `O_NOFOLLOW` 并校验是普通文件（Rust/Python 一致）
- zip 采用 DEFLATE 压缩写入（通过系统 `libz`，不增加 Cargo 依赖），文件名按 UTF-8 标记；文本类文件明显缩小，已压缩格式收益有限
- 这是本机回环 HTTP 服务，没有上传、删除、鉴权账户，也没有多用户隔离；令牌就是全部访问权。非回环 `--host` 会被拒绝；`--no-token` 会关闭令牌并在启动时警告；Rust 侧限制 64 个并发连接，Python 侧 handler 读超时 15 秒

### 4. 快捷筛选热键

```bash
clingx-helper                       # 启动后菜单栏出现放大镜图标
```

配置文件：`~/.config/clingx/filters.json`（`CLINGX_CONFIG` 或 `--config 路径` 可覆盖），是一个数组：

```json
[
  {"name": "快速搜索", "hotkey": "option+space", "input": true},
  {"name": "最近下载", "hotkey": "cmd+option+1", "query": "in:downloads"},
  {"name": "PDF 文档", "hotkey": "cmd+option+3", "query": ".pdf"},
  {"name": "文档里的预算", "hotkey": "cmd+option+5", "query": "[预算] in:documents"}
]
```

- `name` 显示在菜单里；`query` 就是 `clingx search` 的查询；`hotkey` 可省略（省略时只出现在菜单里）
- `input: true` 的条目打开空白的可编辑搜索面板（示例配置里绑定 `option+space`）；其它条目打开同一个面板并预填 `query`，可以继续输入修改
- 快捷键写法：修饰键 `cmd` / `opt` / `ctrl` / `shift` 加号连接若干，最后是单个字母、数字、`F1`–`F20`、`space`、`return`、`tab`、`escape`，例如 `cmd+option+1`、`ctrl+shift+f`、`option+f13`、`option+space`
- 校验配置不启动界面：`clingx-helper --check-config`；`clingx-helper --show` 启动后直接打开搜索面板，`--query "关键字"` 可预填查询（脚本或截图测试用）
- 首次启动引导：默认只在 `clingx.app` 包内首次运行时显示一次性教学（标题、使用步骤、当前输入热键、完全磁盘访问权限提示、「开始使用」和「打开系统设置」按钮，确认后写入 `clingx.onboardingSeen`）；引导关闭前不会启动自动构建，避免首次 TCC 权限弹窗与引导重叠；主搜索面板仍保持零文字约束。开发/测试可用 `--onboarding` 或 `CLINGX_ONBOARDING=1` 强制显示，`--no-onboarding` 关闭
- 菜单栏菜单：点击筛选项打开面板；「快速搜索…」；「重建索引…」；「登录时启动」（仅 `clingx.app` 包内运行，用 `SMAppService` 注册/取消登录项，状态不一致时打开系统登录项设置）；「索引变化时自动刷新」开关（默认开启）；「完全磁盘访问权限…」打开系统设置对应面板；「编辑筛选配置…」；「重新加载配置」；菜单底部显示索引文件数与构建时间；「打开诊断日志」查看本地日志 `~/Library/Logs/clingx/helper.log`（目录 `0700`、文件 `0600`、1 MiB 轮转）。应用不检查更新、不发起任何出站网络请求
- 搜索面板（毛玻璃质感、零文字界面；首次启动引导除外）：整窗使用 `NSVisualEffectView`（`.popover` 材质、背后模糊、圆角 18 pt、细描边、系统阴影、显示/隐藏淡入淡出），颜色全部走系统语义色，随浅色/深色外观切换；顶部是内嵌搜索框（放大镜图标、17 pt 输入、图标清空按钮，无占位文字），结果行 46 pt：系统文件图标 + 名称 + 波浪号缩略路径 + 大小/相对时间（文件夹只显示末尾 `/`，不写「文件夹」），圆角选中高亮与悬停反馈；空状态只用图标（放大镜；索引不存在时下方多一个托盘箭头图标按钮触发构建），没有标题、说明、示例词或 Tooltip
- 搜索面板交互：空查询显示最近修改的文件；输入即搜（30 ms 防抖；粘贴或一次插入多个字符立即搜索；中文输入法组合期间不触发）；支持标准编辑快捷键（⌘V 粘贴、⌘X 剪切、⌘A 全选、⌘Z 撤销 / ⇧⌘Z 重做）；焦点始终留在搜索框，↑/↓ 选择，回车或双击打开并收起面板，⌘R 在访达中显示，⌘C 复制所选路径（搜索框里有选中文本时优先复制文本；多选换行分隔），Esc 收起；支持多选；面板启动后在后台预热，统计信息异步刷新，子进程用 `terminationHandler` 并发读取管道
- 右键上下文菜单：在结果行上右键（自动选中光标下的行，支持多选）可「打开」「在访达中显示」「打开所在文件夹」「复制路径」「复制文件名」「复制所在文件夹路径」，每项带对应 SF Symbols 图标；右键选择多行时对全部选中项生效
- 搜索执行路径：普通查询走持久 `clingx engine` 进程（stdin/stdout 逐行 JSON；索引 mmap 常驻、去重表按模式缓存，索引文件 stamp 变化自动重开并清缓存；空闲 180 秒自动退出释放内存；引擎启动失败/崩溃退出时重启一次，仍失败则回退一次性 `clingx search <query> --json -n 200`）；空查询走引擎 `recent` 命令（失败回退 `dm:thisweek`）；内容查询 `[词]` / `content:` 直接走一次性 CLI，避免 `mdfind`/`rg` 阻塞引擎队列；隐藏面板或退出时取消在途一次性搜索并关闭引擎管道；统计优先从引擎取（失败回退 `clingx index stats --json`）
- 显示全部结果：常规查询先取前 200 条并带上 `total`；如果匹配总数不超过 5,000，120 ms 内没有继续输入就自动用 `all` 拉取全部（例如 `CVE- .pcap SEC/` 先显示 200 条后自动补齐为 516 条）；5,001–50,000 条时右下角数字显示为 `200/6,260`，旁边出现向下圆圈箭头图标按钮，可一键加载全部；超过 5,000 条时滚动到列表底部附近也会按每页 1,000 条自动加载下一页（通过引擎/CLI 的 `offset`），因此超过 50,000 条（例如全盘单字母查询 824,308 项）也能翻页查看，不会在输入时一次性把上百 MB JSON 拉进界面；HUD 始终显示 `已载入/总数` 比例。需要完整列表导出时仍可用 CLI `--all`
- 右下角零文字 HUD：没有底栏、分隔线或状态句；只在右下角按需显示图标与数字——搜索/构建时转圈，未支持函数等警告显示橙色三角，复制路径/文件名/所在文件夹或访达显示后短暂显示绿色对勾，结果数用等宽数字（完整一批显示 `N`，截断显示 `已载入/总数`），手动可展开时追加向下圆圈箭头按钮
- 首次使用或索引不存在时，空状态放大镜下方出现托盘箭头图标按钮；点击或 App 首次自动构建先走快速快照再后台全盘构建（HUD 转圈，完成后自动按当前查询或最近文件刷新结果）；菜单里的「重建索引…」走同一流程；面板不再显示索引年龄等文案，菜单底部仍保留索引文件数与构建时间
- 热键注册冲突或配置错误会以 ⚠︎ 条目显示在菜单里

## 测试

```bash
./rust/build.sh
./helper/build.sh
./bin/ClingXHelper --self-test
./bin/ClingXHelper --ui-self-test
python3 -m unittest discover -s tests -v
$HOME/.cargo/bin/cargo test --manifest-path rust/Cargo.toml
```

共 79 项 Python 测试、24 项 Rust 单元测试、5 项 helper 纯函数自检和 9 项进程内 UI 自检；GitHub Actions（`.github/workflows/ci.yml`）在 macOS 上安装 `ripgrep`（Python 参考实现的 `--deep` oracle 需要）后运行这些测试并做打包冒烟测试：

- `tests/test_clingx.py`（47 项）：Python 参考实现的查询解析（Everything 语法 AST、regex:/dc:/da:/dupe:/case:/startwith:/endwith:/unique:/empty:/attrib:）、索引与排序、Everything 语法端到端（路径词、布尔、分组、通配符、ext:/size:/dm:/dc:/da:/regex:/dupe:/wfn:/path:、新函数、警告）、环视与反向引用、旧版索引的访问时间提示、无权限目录重建复用旧条目、内容搜索（ripgrep / Spotlight 表达式 / mock / 深度选项环境变量）、HTTP 服务（fragment 令牌换 Cookie、查询参数令牌拒绝、搜索、仅限索引内文件的下载、符号链接替换拒绝、非回环地址拒绝、DEFLATE zip、重名处理）、命令行入口与“运行时无出站网络客户端”源码检查
- `tests/test_parity.py`（31 项）：Rust 核心与 Python 参考实现对拍——同一夹具分别建索引，逐项比较搜索结果（路径、顺序、名称、大小、修改时间、总数 `total`、警告）、Everything 语法查询集（含 regex:/dc:/da:/dupe:、新函数、环视反向引用与解析失败警告）、`--all` 全量结果与 `total`、`--offset` 分页、深度内容选项 CLI（Rust 内置搜索与 Python rg oracle 对拍，含 glob 顺序/斜杠与 max-filesize 0）、无权限目录复用、个人目录优先排序、缺失索引行为、统计输出（文本与 JSON，`built_at` 为 UTC）、索引权限/校验和与 `verify`（含载荷位翻转检测和损坏数据库检测）、以及 Rust 文件服务器的全部端点（fragment/Cookie/header 令牌、查询参数令牌拒绝、非回环拒绝、搜索、仅索引内文件下载/打包、索引外文件 403、符号链接替换拒绝、DEFLATE zip、UTF-8 文件名、错误请求）；持久引擎协议测试覆盖多次查询结果与 CLI/Python 一致（含 `all`/`offset` 与 `total`）、坏请求与非法 UTF-8 不退出、stats 与 CLI 输出逐字节一致、索引重建/删除后自动重开与去重缓存失效、空闲自动退出、`recent` 最近文件（mtime 降序、`total == count`）

Rust 二进制未构建时，对拍测试会自动跳过并提示先运行 `./rust/build.sh`。Rust 单元测试覆盖索引损坏/截断校验、校验和/verify、文件权限（0700/0600）、增量更新与完整重建的一致性（文件增删改、目录新建/删除/重命名、目录与文件互换、批量事件顺序无关、各类回退条件）、`getattrlistbulk` 元数据读取和 watcher 忽略规则。UI 自检用进程内合成按键事件验证搜索框 ⌘V/⌘X/⌘A/⌘C 与辅助功能标签，并在结束时恢复系统剪贴板。

## 仓库结构

```
clingx/
├── rust/                  # Rust 核心（主实现，仅依赖 regex + fancy-regex，另链接系统 libz）
│   ├── Cargo.toml
│   ├── build.sh           # cargo build --release 并复制到 bin/clingx
│   └── src/
│       ├── main.rs
│       ├── cli.rs         # 命令行
│       ├── query.rs       # 查询解析
│       ├── index.rs       # 紧凑二进制索引（mmap）
│       ├── search.rs      # 搜索：过滤、评分、Top-K、并行扫描
│       ├── content.rs     # [内容] 搜索：mdfind / 内置 Rust 深度搜索
│       ├── server.rs      # 文件服务器（TcpListener + 线程，令牌/索引限制）
│       ├── engine.rs      # 持久搜索进程（stdin/stdout JSON lines）
│       ├── watch.rs       # FSEvents 索引监听守护进程（防抖、限频、增量更新/回退全量）
│       ├── zip.rs         # 极简 DEFLATE zip 写入器（系统 libz）
│       └── json.rs        # JSON 转义与时间格式化
├── bin/
│   ├── clingx             # Rust 构建产物（gitignore，install.sh 生成）
│   ├── clingx-py          # Python 参考实现启动脚本
│   └── ClingXHelper       # Swift 热键助手（gitignore，构建生成）
├── clingx/                # Python 参考实现（对拍 oracle，也作无 cargo 回退）
│   ├── query.py / index.py / content.py / search.py / server.py / cli.py
├── helper/main.swift      # 菜单栏热键助手（Carbon 全局热键 + AppKit 结果窗口 + 启动 Rust watch）
├── .github/workflows/ci.yml # CI：Rust/Python/helper 测试 + 打包冒烟
├── packaging/             # 双击安装打包：make_icon.swift + build_macos_app.sh（生成 DMG/PKG/ZIP）
├── examples/filters.json  # 示例筛选配置
├── tests/                 # unittest：Python 单元测试 + Rust/Python 对拍测试
├── AGENTS.md / CLAUDE.md  # 项目指南（CLAUDE.md 仅导入 AGENTS.md）
├── README.md
├── install.sh / uninstall.sh
└── LICENSE
```

## 工作原理

- **索引（Rust）**：默认用 `getattrlistbulk` 一次系统调用批量取回目录项与元数据（名称、设备、类型、大小、mtime/atime/btime），按目录任务队列由最多 8 个工作线程并行遍历；不支持或解析异常的目录逐目录回退 `std::fs::read_dir` + `metadata`。收集条目后按路径字节序排序、去重，写入一个文件：192 字节头部 + 名称段 + 路径段 + `is_dir`/`size`/`mtime`/`atime`/`btime` 数组 + 根目录列表。偏移表对齐到 8 字节，读取时整文件 `mmap`，不把 262 MB 读进堆；打开时校验头部计数、段边界、偏移表单调性与 UTF-8，损坏/截断索引会被拒绝而不是触发未定义行为；v1 头部只有 128 字节，仍按旧布局读取。默认数据目录 `0700`、索引文件 `0600`（旧 `0644` 打开时收紧）；v2 头部保留字段 `[144..152)` 保存 FNV-1a 64 校验和（旧索引按 legacy 兼容），`clingx index verify` 可按需做结构 + 全文件校验（Python 参考实现用 SQLite `PRAGMA integrity_check`）重建前先打开旧索引；遍历遇到无权限读取的目录时复制旧索引里该路径前缀下的子树，单个条目元数据读取失败时回退到旧条目
- **查询解析（Rust / Python 同步）**：递归下降解析器把查询编译成 AST：`!` > 空格 AND > `|` OR，`<...>` 分组，`"..."` 字面短语；普通词变名称子串（含 `*`/`?` 时整名通配），含 `/` 或 `\` 的词变路径子串或路径通配，函数映射为 `ext:`、`file:`/`folder:`/`type:`、`size:`、`dm:`/`dc:`/`da:`（本地时区日期范围）、`regex:`（优先编译 `regex`，环视/反向引用等再尝试 `fancy-regex`，非法模式给警告并变成永不匹配节点）、`dupe:`/`sizedupe:`、`unique:`/`distinct:`、`case:`/`nocase:`（包裹子节点强制大小写敏感/不敏感）、`startwith:`/`endwith:`、`empty:`、`attrib:`、`path:`、`wfn:`、`in:`、`fuzzy:` 和内容分组；未支持的 Everything 函数产生警告并变成永不匹配节点
- **搜索（Rust）**：`in:` 目录用按路径排序后的二分查找定位连续区间；扫描时按 AST 求值（ASCII 路径子串/通配走字节快路径；`regex:` 优先在 `regex` 上匹配，需要环视/反向引用时用 `fancy-regex` 在文件名或完整路径上匹配；`dupe:`/`unique:` 建扁平开放寻址去重计数表（u32 打包槽位，按模式缓存），再按 AST 判断是否重复）；正向内容分组先算出路径集合，顶层必需的 Content 节点用路径二分回查索引；每个条目算「完全等于 → 前缀 → 包含 → 通配 → 模糊」得分、路径层级（个人目录可见文件 / 其它可见位置 / 隐藏目录与 `~/Library`）、名称长度；`Collector` 在默认 Top-K 模式下用大小为 `limit` 的最大堆保留前 N 条，`--all`/`all` 模式直接收集全部匹配并排序，`offset` 模式按 `limit + offset` 取 Top-K 后切掉前 `offset` 条，同时统计全部匹配数写入 `total`；全量扫描（>15 万条）时按 8 线程分块，各线程取局部 Top-K（或全量）后归并
- **持久引擎（Rust）**：`clingx engine` 从 stdin 逐行读 JSON 请求（`search`（含可选 `all`/`offset`）/`recent`（最近修改文件）/`stats`/`ping`/`shutdown`），stdout 逐行写 JSON 响应；首次搜索打开索引 mmap，之后每次查询前比对索引文件 stamp（dev/ino/len/mtime），变化即清空去重表缓存并重开；请求解析失败、索引缺失或内部 panic 都返回一行错误 JSON 而不退出；空闲（默认 180 秒，可由 `CLINGX_ENGINE_IDLE_SECS` 覆盖，0 关闭）自行退出释放 mmap 页与缓存
- **内容过滤（Rust）**：每个 `[...]` 分组独立搜索一次得到路径集合——Spotlight 模式翻成 `((kMDItemTextContent == "*alpha*"cd) && ...) || ...`；深度模式用内置的多线程文件系统遍历 + 字面量大小写不敏感匹配（不跟随符号链接、包含隐藏文件、不读 ignore、跳过二进制文件），大小上限默认 64 MB，`CLINGX_DEEP_MAX_SIZE`、`CLINGX_RG_ARGS`（支持 glob 与 max-filesize）、`CLINGX_DEEP_ROOTS` 可覆盖，CLI 的 `--content-root`/`--max-size`/`--rg-arg` 会转成这些环境变量；AST 里的 Content 节点按集合成员判断，`[!x]` 就是 `Not(Content)`。正向内容集合较小（≤5 万条）时直接按路径二分回查索引
- **文件服务器（Rust）**：标准库 `TcpListener` 每连接一线程；默认只绑定 `127.0.0.1`；令牌只从 `X-Token` 请求头或 `HttpOnly` Cookie 读取（查询参数令牌被拒绝），常量时间比较；首页把 `#token` 交给脚本后 `POST /api/auth` 写 Cookie；下载与 zip 请求先解析索引并确认每个路径都是索引里的普通文件，再流式写出 / 写临时 zip（系统 `libz` 原始 DEFLATE 压缩 + CRC32 + UTF-8 文件名标记）
- **热键助手（Swift）**：`RegisterEventHotKey` 注册全局热键，`NSStatusItem` 常驻菜单栏；首次在 app 包内启动时显示一次性引导（含完全磁盘访问权限提示与打开系统设置按钮），引导关闭后再启动自动构建，之后搜索面板（`NSPanel` + 无边框搜索框 + `NSTableView` + 右下角图标/数字 HUD）保持零文字；空查询走引擎 `recent` 显示最近文件；输入变化后防抖，普通查询走持久 `clingx engine`（内容查询走一次性 `clingx search`），失败时回退一次性 CLI；自定义 `IconButton` 直接绘制 SF Symbols/悬停底，所有操作按钮只显示图标，界面不依赖任何解释性文字或 Tooltip（标准右键菜单、菜单栏菜单文字和首次引导除外）；用 `clingx engine` / `clingx index stats --json` 驱动菜单里的索引状态与空状态构建入口；索引缺失时先构建个人目录快速快照再后台全盘构建，并在面板里直接触发 `clingx index build`（保留索引统计里的 `--root`，快速阶段完成后全盘阶段回到默认 roots）；启动 `clingx watch` 子进程负责 FSEvents 监听、防抖、限频与重建，读取其 stdout JSON 事件更新构建状态并刷新结果，菜单可开关、显式构建前停止它；结果列表通过 `offset` 分页加载；`SMAppService` 提供登录项开关；菜单提供完全磁盘访问权限与「打开诊断日志」；helper 写本地诊断日志 `~/Library/Logs/clingx/helper.log`（目录 `0700`、文件 `0600`、1 MiB 轮转），支持 VoiceOver 公告与减少动态效果，不发起任何出站网络请求
- **Python 参考实现**：与 Rust 版 CLI/HTTP/JSON 契约相同，是语义基准；AST 求值逐字镜像 Rust，SQLite 只做可证明必要的预筛（pushdown 必须返回超集；`regex:` 通过注册的 `REGEXP` 函数下推，大小写敏感/前缀后缀/空项/属性也有 SQL 预筛），最终匹配和排序在 Python 里完成；重建时同样复用旧索引里无权限目录的子树；两者结果由对拍测试约束
- 全程不读写 `/Applications/Cling.app`

## 已知限制

- 自动刷新默认走增量更新（文件增删改、目录新建/删除/重命名），但仍会把旧条目归并并重写整个索引文件，不是只改增量片段；根目录事件、索引根集合变化、超过 4,096 条变更路径、FSEvents 要求全盘扫描或元数据不可读时会回退完整重建（本机全盘约 7 秒）。`clingx watch` 在最后一次变化后等待 5 秒防抖、两次更新至少间隔 30 秒；噪声目录（缓存、日志、Application Support、容器等）已排除在监听之外，避免后台持续刷新；未挂载的索引根会保留旧条目并在根全部不可用时退出监听（不会用家目录覆盖索引），需要完整重建但仍有根缺失时只报错不覆盖。两次更新之间索引是快照；菜单可关闭自动刷新。手动或自动重建时，没有权限读取的目录会复用旧索引里的条目（不会凭空丢失旧数据），但其中的新增或改动需要给 `ClingXHelper`/`clingx` 完全磁盘访问权限才能看到
- 首次启动的快速快照只覆盖桌面、文稿、下载和 Applications；全盘后台构建失败时会停留在该快照并提示错误，可再从菜单或空状态按钮重建
- 非 UTF-8 文件名在索引里按 UTF-8 有损转换（`U+FFFD` 替换），极少数异常文件名可能被合并或显示不完整（APFS 通常也会拒绝创建此类名称）
- Spotlight 模式的结果受系统索引状态影响；Rust 深度模式默认只覆盖个人目录、跳过大于 64 MB 的文件和前 64 KB 含 NUL 的二进制文件，可通过 `--content-root`/`CLINGX_DEEP_ROOTS`、`--max-size`/`CLINGX_DEEP_MAX_SIZE`、`--rg-arg`/`CLINGX_RG_ARGS` 调整；内置实现只兼容 `rg` 参数里的 `--glob`/`--iglob`/`-g` 与 `--max-filesize`（glob 按顺序匹配、最后匹配生效，单个 `*` 不跨 `/`，`**` 可跨目录；`--max-filesize 0` 为 0 字节上限；`-l`/`-0`/`-i`/`-F`/`--hidden`/`--no-ignore`/`--no-messages`/`-a`/`--text` 按默认行为接受，其它参数忽略并提示），不是 ripgrep 全部选项；Unicode 大小写折叠仅对常见字符生效。Python 参考实现的 `--deep` 仍调用外部 `rg`
- 查询语法覆盖 Everything 常用子集，已实现 `case:`、`nocase:`、`unique:`/`distinct:`、`empty:`、`attrib:`、`startwith:`、`endwith:`；仍未实现 `runcount:`、`nopath:`、`parent:`、`child:`、`depth:`、`len:`，使用时会提示并返回空结果
- `regex:` 优先走 `regex` crate，含环视/反向引用时回退 `fancy-regex`（更慢，视模式而定）；`dc:`/`da:`、`empty:`、`dupe:`/`unique:` 都按索引快照判定；旧版 v1 索引需重建才能查创建/访问时间
- `dupe:`/`unique:` 的单次 CLI 每次查询重建重复表（`dupe:size` 约 22 ms、`dupe:name` 约 34 ms、默认 `dupe:` 约 44 ms，随索引条目数线性增长）；持久引擎按模式缓存（约 8 MB/张，三种模式最多约 25 MB，空闲 180 秒自动退出释放）
- 热键助手的结果列表按页加载：初始 200 条，≤5,000 条自动拉全，>5,000 条滚动到底部附近按 1,000 条/页继续加载（5,001–50,000 条也可点图标一次展开，超过 50,000 条不提供一次展开）。翻很多页会让结果数组增长到用户主动浏览的规模，仍建议大结果集用 CLI `--all` 导出
- Python 回退路径现在对 `regex:`、大小写敏感、`startwith:`/`endwith:`、`empty:`、`attrib:` 等也能走 SQLite 预筛（`REGEXP`、`instr`、`GLOB`），但 `dupe:`/`unique:`、取反内容查询等仍需整表扫描，大索引上比 Rust 慢；Rust 始终是主实现
- 文件服务器只支持本机回环地址（非回环 `--host` 被拒绝），不提供 TLS、上传、删除、缩略图或 多用户隔离；下载与打包只限索引内的普通文件；zip 已使用 DEFLATE 压缩（系统 `libz`）
- 索引统计里的 `built_at` 现在 Rust 与 Python 都是 UTC 时间（`YYYY-MM-DDTHH:MM:SSZ`）
- `clingx.app` 是菜单栏程序（`LSUIElement`，无 Dock 图标），关闭搜索面板后仍在后台；菜单里有「登录时启动」开关（`SMAppService`，仅 app 包内）；预构建包为 ad-hoc 签名、未公证，且目前只有 macOS arm64 构建，尚无 universal/Intel 二进制；没有自动更新器，也不检查更新，运行时不发起任何出站网络请求
- 不提供 Cling 本体 Pro 功能的解锁；clingx 只是并行的独立工具

## 隐私与安全

- 完全本地、零外发：不包含遥测、崩溃上报、自动更新或任何主动出站网络请求；源码级测试禁止 `URLSession`/GitHub API 等网络客户端进入运行时。
- 本机数据位置与删除方式见 [PRIVACY.md](PRIVACY.md)；威胁模型、文件服务器边界与索引校验见 [SECURITY.md](SECURITY.md)。
- 索引默认目录 `0700`、文件 `0600`（只保存路径/大小/时间等元数据，不保存内容）；诊断日志目录 `0700`、文件 `0600`、1 MiB 轮转；`clingx index verify` 可检查索引结构与校验和。
- 发布签名与公证仍未提供（ad-hoc 签名、未公证）；从非可信渠道下载的二进制不应授予完全磁盘访问权限。

## 许可

MIT，见 [LICENSE](LICENSE)。Cling 及相关名称、程序的权利归 Low Tech Guys 所有。

## English

`clingx` is a standalone, MIT-licensed companion to Cling for macOS. It does **not** modify Cling.app or bypass its Pro licensing; it reimplements four Pro-like capabilities with public macOS APIs.

**Double-click install (recommended for non-developers):** download the latest `clingx-vX.Y.Z-macos-arm64.dmg` (drag `clingx` to Applications) or the `.pkg` installer from [Releases](https://github.com/Yxuan18/clingx/releases/latest), then launch `clingx` from Applications. On first launch it creates default hotkeys, shows a one-time onboarding sheet (including Full Disk Access guidance and a button to open System Settings), opens the search panel, and after onboarding builds a quick index of Desktop/Documents/Downloads/Applications first (searchable within a second on a typical Mac) before completing the full-disk index in the background; the empty search field shows recently modified files as live results. Afterwards the Rust `clingx watch` daemon watches the index roots, applies incremental index updates after a 5-second FSEvents debounce (falling back to a full rebuild when root/must-scan/broad-batch conditions require it; missing roots keep their old entries and skip full rebuilds; minimum 30 s between updates, noisy cache/log/container directories ignored; toggleable from the menu). Prebuilt binaries are ad-hoc signed and not notarized; if macOS blocks the first launch, right-click → Open or use System Settings → Privacy & Security → Open Anyway. Only macOS arm64 (Apple Silicon) is provided; there is no universal/Intel build. Grant Full Disk Access to `clingx` to index or update protected directories such as `~/Library`; a rebuild without it keeps previously indexed entries for unreadable directories but cannot see new changes there. clingx is fully local and makes no outbound network requests: there is no update check, telemetry, or crash reporting. The file server accepts loopback addresses only and rejects non-loopback `--host` values; it does not expose files to the LAN. Index files are created `0600` in a `0700` data directory, and the helper keeps local diagnostic logs at `~/Library/Logs/clingx/helper.log` (`0700`/`0600`, 1 MiB rotation). See `PRIVACY.md` and `SECURITY.md` for the data locations and threat model.

- **Full-disk index** — `clingx index build`, then `clingx search <query>` (compact mmap'd binary index with mtime/atime/btime, ~262 MB for 1.57M entries; bulk `getattrlistbulk` + parallel directory scanning, ~6.8 s for 1.57M entries on Apple Silicon in local testing; Everything-compatible query syntax: AND/OR/NOT, `<...>` grouping, quotes, `*`/`?` wildcards, path terms like `SEC/`, `ext:` `file:` `folder:` `type:` `size:` `dm:` `dc:` `da:` `regex:` `dupe:` `sizedupe:` `unique:` `empty:` `attrib:` `case:` `nocase:` `startwith:` `endwith:` `path:` `wfn:`, plus clingx extensions `in:`, `fuzzy:`, `[content]`); `--offset` supports paging
- **Content search** — `[alpha beta]`, `[a|b]`, `[!x]` via Spotlight (`mdfind`), or `--deep` via a built-in Rust walker/searcher (no `rg` dependency) with configurable roots, max size, and glob/max-filesize flags (`--content-root`, `--max-size`, `--rg-arg`, or `CLINGX_DEEP_*` / `CLINGX_RG_ARGS`)
- **File server** — `clingx serve` (localhost by default; web search, downloads and zip restricted to indexed files; token delivered via URL fragment → HttpOnly cookie, `X-Token` header for API clients; multi-select DEFLATE zip)
- **Quick filters** — `clingx-helper` menu-bar app with global hotkeys from `~/.config/clingx/filters.json`, one-time first-launch onboarding (including Full Disk Access guidance), recent-file empty state, quick-first indexing, Rust `clingx watch` FSEvents auto-refresh with incremental updates, debounce/rate-limit/noise filtering, scroll paging of large result sets, login-item toggle inside the app bundle, Full Disk Access menu shortcut, and manual check-for-updates

The core (index, search, content, CLI, server) is a self-contained Rust binary whose crate dependencies are `regex` and `fancy-regex` (plus system `libz` for zip compression); the menu-bar helper is Swift; the original Python implementation is kept as the behavioral oracle and is checked against Rust by `tests/test_parity.py`. Run `./install.sh` to build and link both commands into `~/.local/bin` (needs `cargo` and `swiftc`; falls back to Python without `cargo`). Tests: `./rust/build.sh && python3 -m unittest discover -s tests -v`. Not affiliated with Low Tech Guys.
