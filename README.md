# clingx — Cling 的伴随扩展

[Cling](https://lowtechguys.com/cling) 是 macOS 文件搜索工具，部分能力属于 Pro。clingx 是一个独立的开源伴随工具：**不修改 Cling.app，不改动也不绕过它的授权校验**，用 macOS 公开接口实现与四项 Pro 能力相近的效果。

核心（索引、搜索、内容过滤、文件服务器、命令行）用 **Rust** 重写为单个自包含二进制（只依赖一个正则 crate `regex`，静态编译进二进制）；菜单栏热键助手保持 **Swift**；Python 版本保留为参考实现，用来做对拍测试（也作为没有 cargo 时的回退）。

| Cling Pro 里的能力 | clingx 的对应实现 | 做法 |
|---|---|---|
| Everything 风格全盘索引 | `clingx index build` / `clingx search` | 单文件紧凑二进制索引（mmap、按路径排序，含修改/访问/创建时间，1.57M 条 ~262 MB） |
| Content search `[text]` | 查询里的 `[词]` | 默认走 Spotlight（`mdfind`）；`--deep` 走 ripgrep 逐字节搜索 |
| File server | `clingx serve` | 网页搜索、单文件下载、多选打包 zip；默认随机访问令牌 |
| Quick Filters | `clingx-helper` | 菜单栏常驻，全局热键打开搜索面板（输入即搜）；回车打开、⌘R 在访达中显示、⌘C 复制路径 |

不在范围内：Cling 界面内的 Folder/Volume Filters、Scripts、System/Root scopes 等其它 Pro 功能。Cling 自身被 Pro 锁住的原生功能仍需要在 Cling 内购买授权；clingx 与 Low Tech Guys 无关，也没有得到其背书。

## 安装

### 双击安装（推荐，普通用户）

1. 打开 [Releases](https://github.com/Yxuan18/clingx/releases/latest)。
2. 任选一种安装方式：
   - **拖入安装**：下载 `clingx-v0.3.0-macos-arm64.dmg`，双击打开，把 `clingx` 拖到 `Applications`。
   - **安装包**：下载 `clingx-v0.3.0-macos-arm64.pkg`，双击并按提示安装到 `Applications`。
3. 在「应用程序」里双击 `clingx`。首次启动会自动：
   - 创建默认热键配置 `~/.config/clingx/filters.json`
   - 打开搜索面板
   - 若还没有索引，在后台自动建立全盘索引（右下角转圈；完成后回到放大镜图标）
4. 菜单栏出现放大镜图标；关闭面板后程序仍在后台待命，按 `Option+Space` 呼出搜索。

> 预构建包为 ad-hoc 签名、未公证。若系统提示「无法打开」或「未验证开发者」：在 Finder 中右键 `clingx` → 打开 → 再点「打开」，或到「系统设置 → 隐私与安全性」点「仍要打开」。目前只提供 macOS arm64（Apple Silicon）构建。
>
> 要索引 `~/Library` 等受保护目录时，到「系统设置 → 隐私与安全性 → 完全磁盘访问权限」勾选 `clingx`。

### 源码安装（开发者）

要求：

- macOS 14+
- [Rust 工具链](https://rustup.rs)（`cargo`，用来编译核心；`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`，装完执行 `. "$HOME/.cargo/env"`）
- Swift 工具链（`swiftc`，随 Xcode Command Line Tools 提供，用来编译热键助手）
- Python 3.10+ 仅用于参考实现与对拍测试；没有 cargo 时会回退到 Python 版 CLI
- 内容搜索的 `--deep` 模式需要 [ripgrep](https://github.com/BurntSushi/ripgrep)（`brew install ripgrep`），默认的 Spotlight 模式不需要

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
- 索引是快照，不是实时监听；文件有变化后重新运行 `clingx index build` 即可（先写临时文件，完成后原子替换，搜索不会读到半成品）
- 本机实测：1,228,970 个文件 + 337,750 个文件夹，构建约 15 秒，索引 261.6 MB（v1 为 237.6 MB；Python + SQLite 版约 540 MB）
- 无权限读取的目录会被静默跳过。要覆盖 `~/Library` 等受保护位置，给终端（或运行 clingx 的程序）授予 **系统设置 → 隐私与安全性 → 完全磁盘访问权限**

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
| `regex:^cve-\d{4}\.pcap$`、`regex:"^(a\|b)\.pdf$"` | 正则匹配（大小写不敏感）；模式里含 `/` 时匹配完整路径，否则匹配文件名。Rust `regex` 语法，不支持环视和反向引用；模式含空格、`\|`、`<`、`>` 时用引号包住 |
| `dupe:`、`dupe:name`、`dupe:size`、`sizedupe:` | 重复文件：默认同名（忽略大小写）+ 同大小 + 修改时间同一秒；`dupe:name` 只看同名，`dupe:size`（或 `sizedupe:`）只看同大小；目录不参与，重复判定是全索引范围的（`in:` 等条件只过滤结果） |
| `wfn:report_2026.pdf`、`wfn:*.pcap` | 整文件名匹配（大小写不敏感） |
| `[alpha beta]`、`[a \| b]`、`[!old]`、`content:term` | clingx 扩展：文件内容过滤（默认 Spotlight，`--deep` 用 ripgrep） |
| `in:downloads`、`in:/path`、`in:"/带空格的路径"` | clingx 扩展：限定目录；别名 `downloads` `desktop` `documents` `pictures` `music` `movies` `home` `applications` `library`；多个用逗号分隔（任一命中） |
| `fuzzy:clg` | clingx 扩展：子序列模糊匹配（`clinging-guide` 可被 `clg` 命中） |
| `'foo` | clingx 扩展：名称字面包含 `foo`（不解析通配符） |

- 默认是 Everything 风格的子串匹配，不做子序列模糊匹配；需要模糊匹配时写 `fuzzy:词`
- `.pdf` 按 Everything 语义是名称子串（也会匹配 `a.pdf.bak`）；要限定扩展名请用 `ext:pdf` 或 `*.pdf`
- 通配路径模式若不以 `/`、`*`、`?` 开头，会自动补 `*` 前缀（`SEC/*.pcap` 与 `*/SEC/*.pcap` 都能匹配完整路径）
- 优先级：`!` > 空格（AND）> `\|`（OR）；用 `<...>` 显式分组，例如 `report <budget|draft>`
- 未支持的 Everything 函数：`case:`、`unique:`、`empty:`、`attrib:`、`startwith:` `endwith:` 等——使用时会给出提示（CLI stderr、JSON `warnings`、热键助手右下角橙色警告图标）并返回空结果，不会静默改变语义
- `dc:`/`da:` 受快照限制：时间是建索引那一刻的值，之后读文件改变 atime 不会被记录；旧版 v1 索引缺少这两个字段，查询会给出重建提示并返回空结果
- `regex:` 走 `regex` crate：比名字子串慢（全盘 1.2M 条约 17–21 ms），也不支持环视和反向引用（`(?=...)`、`\1` 等），这些写法会给出解析失败提示；Python 参考实现会提前拒绝同类写法以保持对拍一致
- `dupe:` 的重复表按需构建：扁平开放寻址表的槽位打包为 u32（直接比较索引里的名称，不再为每个文件分配字符串；2^21 槽位约 8 MB/张）。单次 CLI 每次查询重建：`dupe:size` 约 22 ms、`dupe:name` 约 34 ms、默认 `dupe:` 约 44 ms（Rust 内部计时，全盘 120 万文件）；持久引擎命中缓存后约 13–15 ms（helper 端到端约 21 ms）；全盘同名同大小同秒的文件都会被标出
- 内容搜索默认用 Spotlight（`mdfind`），速度快，但只覆盖已进入 Spotlight 索引的文稿；`--deep` 改用 ripgrep 逐字节搜索，未写 `in:` 时只搜个人目录（`~`），单文件上限 64 MB；找不到 `rg` 时会在 stderr 提示，而不是静默返回空结果
- 排序：匹配得分（完全等于 → 前缀 → 包含 → 通配 → 模糊）→ 路径层级（个人目录里的可见文件 → 其它可见位置 → 隐藏目录和 `~/Library` 等应用数据）→ 名称长度 → 路径
- 输出：默认每行一个路径；`--json` 输出 `{"query","count","total","elapsedMs","results":[{"path","name","is_dir","size","mtime"}],"warnings"?}`；`count` 是本次返回的条数，`total` 是匹配总数
- 默认最多 200 条，`-n` 调整；`--all` 不截断，返回全部匹配项（`count == total`）
- 本机实测（Rust CLI，含进程启动）：`version` 2.9 ms；`in:downloads .pdf` 4.0 ms；`CVE-2026 .pcap SEC/` 4.6 ms；`readme` 5.3 ms；`*.pcap SEC/` 7.7 ms；`dc:today` / `da:today` 约 4–7 ms；`regex:.*\.rs$` 约 18 ms；`dupe:size .pdf in:~/SEC` 约 20 ms；`--deep` 小目录 7–16 ms；Spotlight 内容查询由 `mdfind` 决定，约 0.4–0.5 秒
- 持久引擎热查询（helper 内实测，含 IPC 到主线程回调）：`in:downloads .pdf` 0.5 ms；`readme` 约 5 ms；`regex:.*\.rs$` 约 21 ms；`dupe:size` 冷启动约 39 ms、`dupe:` 缓存命中约 21 ms；内容查询 `[alpha]` 路由到一次性 CLI（`mdfind` 约 0.57 秒），不阻塞引擎

### 3. 文件服务器

```bash
clingx serve                        # 监听 0.0.0.0:8765，随机令牌
clingx serve --port 9000 --token s3cret
clingx serve --host 127.0.0.1       # 只允许本机
```

启动后会打印可访问的网址（本机、局域网，以及 Tailscale 100.x 地址）。浏览器打开首页即可搜索、下载文件、勾选多个文件打包成 zip 下载。

- 访问令牌可通过 `?token=…`、`X-Token` 请求头或首页写入的 Cookie 提交；默认每次启动随机生成
- 接口：`GET /healthz`、`GET /api/search?q=&n=`、`GET /download?path=`、`POST /api/zip`（请求体 `{"paths":[...]}`）
- zip 采用 STORED（不压缩）写入，文件名按 UTF-8 标记；压缩包体积会接近所选文件大小之和
- 这是明文 HTTP 服务，没有上传、删除、鉴权账户；令牌就是全部访问权。只在可信网络里用；`--no-token` 会关闭令牌并在启动时警告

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
- 菜单栏菜单：点击筛选项打开面板；「快速搜索…」；「重建索引…」；「编辑筛选配置…」；「重新加载配置」；菜单底部显示索引文件数与构建时间
- 搜索面板（毛玻璃质感、零文字界面）：整窗使用 `NSVisualEffectView`（`.popover` 材质、背后模糊、圆角 18 pt、细描边、系统阴影、显示/隐藏淡入淡出），颜色全部走系统语义色，随浅色/深色外观切换；顶部是内嵌搜索框（放大镜图标、17 pt 输入、图标清空按钮，无占位文字），结果行 46 pt：系统文件图标 + 名称 + 波浪号缩略路径 + 大小/相对时间（文件夹只显示末尾 `/`，不写「文件夹」），圆角选中高亮与悬停反馈；空状态只用图标（放大镜；索引不存在时下方多一个托盘箭头图标按钮触发构建），没有标题、说明、示例词或 Tooltip
- 搜索面板交互：输入即搜（30 ms 防抖；粘贴或一次插入多个字符立即搜索；中文输入法组合期间不触发）；焦点始终留在搜索框，↑/↓ 选择，回车或双击打开并收起面板，⌘R 在访达中显示，⌘C 复制所选路径（搜索框里有选中文本时优先复制文本；多选换行分隔），Esc 收起；支持多选；面板启动后在后台预热，统计信息异步刷新，子进程用 `terminationHandler` 并发读取管道
- 右键上下文菜单：在结果行上右键（自动选中光标下的行，支持多选）可「打开」「在访达中显示」「打开所在文件夹」「复制路径」「复制文件名」「复制所在文件夹路径」，每项带对应 SF Symbols 图标；右键选择多行时对全部选中项生效
- 搜索执行路径：普通查询走持久 `clingx engine` 进程（stdin/stdout 逐行 JSON；索引 mmap 常驻、去重表按模式缓存，索引文件 stamp 变化自动重开并清缓存；空闲 180 秒自动退出释放内存；引擎启动失败/崩溃退出时重启一次，仍失败则回退一次性 `clingx search <query> --json -n 200`）；内容查询 `[词]` / `content:` 直接走一次性 CLI，避免 `mdfind`/`rg` 阻塞引擎队列；隐藏面板或退出时取消在途一次性搜索并关闭引擎管道；统计优先从引擎取（失败回退 `clingx index stats --json`）
- 显示全部结果：常规查询先取前 200 条并带上 `total`；如果匹配总数不超过 5,000，120 ms 内没有继续输入就自动用 `all` 拉取全部（例如 `CVE- .pcap SEC/` 先显示 200 条后自动补齐为 516 条）；5,001–50,000 条时右下角数字显示为 `200/6,260`，旁边出现向下圆圈箭头图标按钮，点击后加载全部并更新为 `6,260`；超过 50,000 条只显示前 200 条并保留 `200/824,308` 这类数字比例，不提供展开图标，避免逐字输入时把数十万条结果（约 177 MB JSON）拉进界面（需要完整列表时用 CLI `--all`）
- 右下角零文字 HUD：没有底栏、分隔线或状态句；只在右下角按需显示图标与数字——搜索/构建时转圈，未支持函数等警告显示橙色三角，复制路径/文件名/所在文件夹或访达显示后短暂显示绿色对勾，结果数用等宽数字（完整一批显示 `N`，截断显示 `已载入/总数`），手动可展开时追加向下圆圈箭头按钮
- 首次使用或索引不存在时，空状态放大镜下方出现托盘箭头图标按钮，点击后在后台构建（HUD 转圈，完成后自动按当前查询刷新结果）；菜单里的「重建索引…」走同一流程；面板不再显示索引年龄等文案，菜单底部仍保留索引文件数与构建时间
- 热键注册冲突或配置错误会以 ⚠︎ 条目显示在菜单里

## 测试

```bash
./rust/build.sh
python3 -m unittest discover -s tests -v
```

共 60 项测试：

- `tests/test_clingx.py`（38 项）：Python 参考实现的查询解析（Everything 语法 AST、regex:/dc:/da:/dupe:）、索引与排序、Everything 语法端到端（路径词、布尔、分组、通配符、ext:/size:/dm:/dc:/da:/regex:/dupe:/wfn:/path:、警告）、旧版索引的访问时间提示、内容搜索（ripgrep / Spotlight 表达式 / mock）、HTTP 服务（令牌、搜索、下载、zip、重名处理）与命令行入口
- `tests/test_parity.py`（22 项）：Rust 核心与 Python 参考实现对拍——同一夹具分别建索引，逐项比较搜索结果（路径、顺序、名称、大小、修改时间、总数 `total`、警告）、Everything 语法查询集（含 regex:/dc:/da:/dupe: 与解析失败警告）、`--all` 全量结果与 `total`、个人目录优先排序、缺失索引行为、统计输出（文本与 JSON）、以及 Rust 文件服务器的全部端点（令牌、搜索、下载、zip、UTF-8 文件名、错误请求）；持久引擎协议测试覆盖多次查询结果与 CLI/Python 一致（含 `all` 全量模式与 `total`）、坏请求与非法 UTF-8 不退出、stats 与 CLI 输出逐字节一致、索引重建/删除后自动重开与去重缓存失效、空闲自动退出

Rust 二进制未构建时，对拍测试会自动跳过并提示先运行 `./rust/build.sh`。

## 仓库结构

```
clingx/
├── rust/                  # Rust 核心（主实现，仅依赖 regex crate）
│   ├── Cargo.toml
│   ├── build.sh           # cargo build --release 并复制到 bin/clingx
│   └── src/
│       ├── main.rs
│       ├── cli.rs         # 命令行
│       ├── query.rs       # 查询解析
│       ├── index.rs       # 紧凑二进制索引（mmap）
│       ├── search.rs      # 搜索：过滤、评分、Top-K、并行扫描
│       ├── content.rs     # [内容] 搜索：mdfind / ripgrep
│       ├── server.rs      # 文件服务器（TcpListener + 线程）
│       ├── engine.rs      # 持久搜索进程（stdin/stdout JSON lines）
│       ├── zip.rs         # 极简 STORED zip 写入器
│       └── json.rs        # JSON 转义与时间格式化
├── bin/
│   ├── clingx             # Rust 构建产物（gitignore，install.sh 生成）
│   ├── clingx-py          # Python 参考实现启动脚本
│   └── ClingXHelper       # Swift 热键助手（gitignore，构建生成）
├── clingx/                # Python 参考实现（对拍 oracle，也作无 cargo 回退）
│   ├── query.py / index.py / content.py / search.py / server.py / cli.py
├── helper/main.swift      # 菜单栏热键助手（Carbon 全局热键 + AppKit 结果窗口）
├── packaging/             # 双击安装打包：make_icon.swift + build_macos_app.sh（生成 DMG/PKG/ZIP）
├── examples/filters.json  # 示例筛选配置
├── tests/                 # unittest：Python 单元测试 + Rust/Python 对拍测试
├── AGENTS.md / CLAUDE.md  # 项目指南（CLAUDE.md 仅导入 AGENTS.md）
├── README.md
├── install.sh / uninstall.sh
└── LICENSE
```

## 工作原理

- **索引（Rust）**：`std::fs::read_dir` 遍历根目录，收集条目后按路径字节序排序、去重，写入一个文件：192 字节头部 + 名称段 + 路径段 + `is_dir`/`size`/`mtime`/`atime`/`btime` 数组 + 根目录列表。偏移表对齐到 8 字节，读取时整文件 `mmap`，不把 262 MB 读进堆；v1 头部只有 128 字节，仍按旧布局读取
- **查询解析（Rust / Python 同步）**：递归下降解析器把查询编译成 AST：`!` > 空格 AND > `|` OR，`<...>` 分组，`"..."` 字面短语；普通词变名称子串（含 `*`/`?` 时整名通配），含 `/` 或 `\` 的词变路径子串或路径通配，函数映射为 `ext:`、`file:`/`folder:`/`type:`、`size:`、`dm:`/`dc:`/`da:`（本地时区日期范围）、`regex:`（解析时编译，非法模式给警告并变成永不匹配节点）、`dupe:`/`sizedupe:`、`path:`、`wfn:`、`in:`、`fuzzy:` 和内容分组；未支持的 Everything 函数产生警告并变成永不匹配节点
- **搜索（Rust）**：`in:` 目录用按路径排序后的二分查找定位连续区间；扫描时按 AST 求值（ASCII 路径子串/通配走字节快路径；`regex:` 在已编译的正则上匹配文件名或完整路径；`dupe:` 建扁平开放寻址去重计数表（u32 打包槽位，按模式缓存），再按 AST 判断是否重复）；正向内容分组先算出路径集合，顶层必需的 Content 节点用路径二分回查索引；每个条目算「完全等于 → 前缀 → 包含 → 通配 → 模糊」得分、路径层级（个人目录可见文件 / 其它可见位置 / 隐藏目录与 `~/Library`）、名称长度；`Collector` 在默认 Top-K 模式下用大小为 `limit` 的最大堆保留前 N 条，`--all`/`all` 模式直接收集全部匹配并排序，同时统计全部匹配数写入 `total`；全量扫描（>15 万条）时按 8 线程分块，各线程取局部 Top-K（或全量）后归并
- **持久引擎（Rust）**：`clingx engine` 从 stdin 逐行读 JSON 请求（`search`（含可选 `all`）/`stats`/`ping`/`shutdown`），stdout 逐行写 JSON 响应；首次搜索打开索引 mmap，之后每次查询前比对索引文件 stamp（dev/ino/len/mtime），变化即清空去重表缓存并重开；请求解析失败、索引缺失或内部 panic 都返回一行错误 JSON 而不退出；空闲（默认 180 秒，可由 `CLINGX_ENGINE_IDLE_SECS` 覆盖，0 关闭）自行退出释放 mmap 页与缓存
- **内容过滤（Rust）**：每个 `[...]` 分组独立搜索一次得到路径集合——Spotlight 模式翻成 `((kMDItemTextContent == "*alpha*"cd) && ...) || ...`，深度模式用 `rg -l -0 -i -F --hidden --no-ignore`；AST 里的 Content 节点按集合成员判断，`[!x]` 就是 `Not(Content)`。正向内容集合较小（≤5 万条）时直接按路径二分回查索引
- **文件服务器（Rust）**：标准库 `TcpListener` 每连接一线程；令牌比较用常量时间比较；下载流式写出；zip 先写临时文件（STORED + CRC32 + UTF-8 文件名标记）再流式返回并删除
- **热键助手（Swift）**：`RegisterEventHotKey` 注册全局热键，`NSStatusItem` 常驻菜单栏；搜索面板（`NSPanel` + 无边框搜索框 + `NSTableView` + 右下角图标/数字 HUD）在输入变化后防抖，普通查询走持久 `clingx engine`（内容查询走一次性 `clingx search`），失败时回退一次性 CLI；自定义 `IconButton` 直接绘制 SF Symbols/悬停底，所有操作按钮只显示图标，界面不依赖任何解释性文字或 Tooltip（标准右键菜单和菜单栏菜单文字除外）；用 `clingx engine` / `clingx index stats --json` 驱动菜单里的索引状态与空状态构建入口，并且可以在面板里直接触发 `clingx index build`
- **Python 参考实现**：与 Rust 版 CLI/HTTP/JSON 契约相同，是语义基准；AST 求值逐字镜像 Rust，SQLite 只做可证明必要的预筛（pushdown 必须返回超集），最终匹配和排序在 Python 里完成；两者结果由对拍测试约束
- 全程不读写 `/Applications/Cling.app`

## 已知限制

- 索引不监听文件系统变化；增删文件后需要重建（Rust 版单线程构建，全盘约 22 秒）。热键助手会在菜单里显示索引文件数与构建时间，并提供一键重建（面板空状态只有索引缺失时才出现图标构建入口）；如果从助手触发构建且需要读取 `~/Library` 等受保护目录，同样需要给 `ClingXHelper` 完全磁盘访问权限
- 非 UTF-8 文件名在索引里会按 UTF-8 有损转换（`U+FFFD` 替换），极少数异常文件名可能被合并或显示不完整
- 索引是快照：只写临时文件后原子替换，没有增量更新
- Spotlight 模式的结果受系统索引状态影响；深度模式默认只覆盖个人目录、跳过大于 64 MB 的文件，且没有透传 ripgrep 的全部选项
- 查询语法只覆盖 Everything 的常用子集：`case:`、`unique:`、`empty:`、`attrib:`、`startwith:`/`endwith:` 等尚未实现，会给出提示并返回空结果
- `regex:` 用 Rust `regex` crate，不支持环视和反向引用；`dc:`/`da:` 是索引快照值（atime 之后变化不会被记录，旧版 v1 索引需重建）；`dupe:` 默认按「同名 + 同大小 + 修改时间同一秒」判定，单次 CLI 每次查询重建重复表（`dupe:size` 约 22 ms、`dupe:name` 约 34 ms、默认 `dupe:` 约 44 ms，随索引条目数线性增长），持久引擎按模式缓存（约 8 MB/张，三种模式最多约 25 MB；空闲 180 秒自动退出释放）
- 热键助手对超大数据集设了显示上限：自动拉全 ≤5,000 项、点击可拉全 ≤50,000 项，超过 50,000 项只显示前 200 项并在 HUD 保留数字比例（全盘单字母查询实测 824,308 项、约 177 MB JSON、Rust 约 716 MB RSS）；需要完整列表时用 `clingx search … --all` 输出到文件或管道
- Python 回退路径在预筛不可用的查询（如只有 `[!old]`、`foo | [x]`、`regex:`、`dupe:`）下会逐行扫描整张表，大索引上比 Rust 慢；Rust 始终是主实现
- 文件服务器不做 TLS、上传、删除、缩略图，也没有多用户隔离；zip 不压缩（STORED）
- 索引统计里的 `built_at` 使用 UTC 时间（Python 版为本地时区）
- `clingx.app` 是菜单栏程序（`LSUIElement`，无 Dock 图标），关闭搜索面板后仍在后台；登录自启动需要在「系统设置 → 通用 → 登录项」添加它；预构建包为 ad-hoc 签名、未公证，且目前只有 macOS arm64 构建
- 不提供 Cling 本体 Pro 功能的解锁；clingx 只是并行的独立工具

## 许可

MIT，见 [LICENSE](LICENSE)。Cling 及相关名称、程序的权利归 Low Tech Guys 所有。

## English

`clingx` is a standalone, MIT-licensed companion to Cling for macOS. It does **not** modify Cling.app or bypass its Pro licensing; it reimplements four Pro-like capabilities with public macOS APIs.

**Double-click install (recommended for non-developers):** download `clingx-v0.3.0-macos-arm64.dmg` (drag `clingx` to Applications) or the `.pkg` installer from [Releases](https://github.com/Yxuan18/clingx/releases/latest), then launch `clingx` from Applications. On first launch it creates default hotkeys, opens the search panel, and builds the index automatically. Prebuilt binaries are ad-hoc signed and not notarized; if macOS blocks the first launch, right-click → Open or use System Settings → Privacy & Security → Open Anyway. Only macOS arm64 (Apple Silicon) is provided.

- **Full-disk index** — `clingx index build`, then `clingx search <query>` (compact mmap'd binary index with mtime/atime/btime, ~262 MB for 1.57M entries; Everything-compatible query syntax: AND/OR/NOT, `<...>` grouping, quotes, `*`/`?` wildcards, path terms like `SEC/`, `ext:` `file:` `folder:` `type:` `size:` `dm:` `dc:` `da:` `regex:` `dupe:` `sizedupe:` `path:` `wfn:`, plus clingx extensions `in:`, `fuzzy:`, `[content]`)
- **Content search** — `[alpha beta]`, `[a|b]`, `[!x]` via Spotlight (`mdfind`), or `--deep` via ripgrep
- **File server** — `clingx serve` (web search, downloads, multi-select zip, random token by default)
- **Quick filters** — `clingx-helper` menu-bar app with global hotkeys from `~/.config/clingx/filters.json`

The core (index, search, content, CLI, server) is a self-contained Rust binary whose only crate dependency is `regex`; the menu-bar helper is Swift; the original Python implementation is kept as the behavioral oracle and is checked against Rust by `tests/test_parity.py`. Run `./install.sh` to build and link both commands into `~/.local/bin` (needs `cargo` and `swiftc`; falls back to Python without `cargo`). Tests: `./rust/build.sh && python3 -m unittest discover -s tests -v`. Not affiliated with Low Tech Guys.
