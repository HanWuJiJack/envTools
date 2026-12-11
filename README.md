# devkit

一键安装 / 卸载 / 更新 macOS 与 Windows 开发环境。提供命令行和 Web 页面两种操作方式，面向国内与海外网络环境做了镜像适配。

当前版本：`0.2.0`

---

## 一、它解决什么问题

新机器装开发环境，通常要重复做这些事：装 Xcode CLT / Homebrew（或 winget）、选包管理器、装版本管理工具（fnm / g / SDKMAN! / uv 等）、切下载源、装具体语言版本、配置 shell 环境变量。devkit 把这些步骤收敛成一个流程，并且：

- **先看命令再执行**：所有操作默认 dry-run，只展示将要执行的命令，确认后才真正改动系统。
- **国内外环境一键切换**：一个「国内 / 海外」开关联动所有下载源，也可单独微调。
- **版本列表是实时拉取的**：选择版本工具后自动从镜像源获取全量可装版本，页面按「大版本 → 小版本」两级选择，而不是写死几个。
- **卸载中心**：卸载不再藏在「目标 → 操作」的下拉里，而是独立的「卸载中心」页签。一次扫描列出全部可卸载项（工具本体 / Homebrew 已安装包 / 各版本管理器内已装版本），支持搜索、分组全选、已选计数；每项标注占用体积、将被删除的路径与风险（当前默认版本 = 高危、被其它包依赖、作为依赖自动安装）；底部「将执行」摘要给出预计释放空间（已做体积去重），高危项必须单独勾选确认才允许执行，仍保留 dry-run。
- **卸载前环境预检**：扫描时先检测主机登录 shell（`$SHELL`），把 `~/.local/bin`、`~/.cargo/bin`、`~/.g/bin`、`~/.jabba/bin`、`~/.pyenv/bin`、Homebrew 等用户工具目录补进子进程 PATH，并在该 shell 中逐项探测 `brew / npm / fnm / nvm / g / gvm / sdk / jabba / uv / pyenv / rustup` 是否可达；页面显示终端、配置文件与每项可用性，可点「重新检测环境」。卸载命令在登录 shell 中执行，命令不可达或执行失败时自动改为直接删除扫描时列出的精确版本目录，不会再因第一项 `command not found` 中断整个任务。探测结果缓存 10 秒，连续勾选预览不卡顿。
- **操作可回退**：卸载提供 dry-run 预览，Xcode 不在卸载目标内；执行中也可主动取消，立即终止当前子进程。
- **无交互式确认**：确认统一在网页完成；所有外部命令的 stdin 都关闭，不会出现 `g self uninstall` 的 `(Y/n)` 之类提示把后台任务挂住。

## 二、功能范围

### 系统准备层
| 项目 | 说明 |
| --- | --- |
| Xcode CLT | 安装命令行工具（macOS） |
| Xcode | 动态读取 xcodereleases.com，按当前系统版本筛选 5–10 个可装版本 |
| Homebrew | 多源可选（清华 / 中科大 / 官方），不设默认，由用户或环境开关决定 |
| Git | 支持 brew / CLT / 镜像等方式安装 |

### 语言与环境
| 语言 | 版本管理工具 | 下载源（国内示例） |
| --- | --- | --- |
| Node.js | fnm（推荐）、nvm | npmmirror |
| Go | voidint/g、gvm（工具本体默认用官方安装脚本） | 阿里云 golang |
| Java | SDKMAN!、Jabba | 华为云 / 清华 Adoptium 镜像（SDKMAN! 候选索引固定官方 API） |
| Python | uv（推荐）、pyenv | npmmirror / 清华 |
| Rust | rustup | 清华 rustup 镜像 |

每种语言都支持**安装 / 更新**两种操作（卸载统一在「卸载中心」）。更新针对的是版本管理器自身（fnm、g、SDKMAN!、uv、rustup 等），不会改动已安装的语言版本。

### Maven（Java 构建工具）
- 目标里单独提供 **Maven**，操作有「安装」「更新」「切换镜像源」；卸载在「卸载中心」。
- **下载源**：阿里云 / 华为云 / 腾讯云 / 官方四选一。settings.xml 只写入带 `devkit` 标记的 `<mirror>`（`mirrorOf` 为 `central`），首次改动前自动备份为 `settings.xml.devkit-backup`；用户已有的镜像、私有仓库与凭据全部保留。
- **本体安装**：国内镜像直下 tar.gz 解压到 `~/.devkit/maven`（阿里云无二进制镜像时自动回退华为云 / 腾讯云 / 官方 archive）；也可选 `brew install maven`。
- **已知行为**：
  - devkit 的镜像会插入到 `<mirrors>` 最前面并优先生效，若文件里已有其它镜像，预览与日志都会明确提示。
  - 预览（dry-run）只打印将下载 / 解压 / 写入的内容，不会真实下载或改动任何文件。
  - 未检测到 `java` 时跳过 `mvn -v` 验证并给出告警，不会让整个任务失败。
  - 卸载只移除 devkit 自己的镜像块与 shell 配置块，`~/.m2/repository` 缓存不会删除。

### Web 页面
新版本页面是三段式、全部下拉框的简约布局：

1. **配置任务** — 网络环境（国内 / 海外）→ 目标 → 操作，选完自动带出推荐配置并生成命令。
2. **命令预览** — 展示完整命令、说明和注意事项，「确认执行」按钮（预览模式下变为「预览执行」）。
3. **执行日志** — 实时输出 + 历史任务列表，刷新或重启后仍可回看；每条可单独删除，也可一键清空已结束的任务（运行中的需先取消）。

所有选择通过 `localStorage` 持久化。

---

## 三、技术栈

- **后端**：Rust 2024 edition，axum 0.8 + tokio，clap CLI，REST API + 后台任务。
- **前端**：Vue 3 + Vite 6，无 UI 框架依赖。
- **嵌入**：`build.rs` 在编译期把 `web/dist` 生成资源表并 `include_bytes!` 进二进制，发布包不依赖外部 `web/dist`。
- **交叉编译**：macOS 原生 + Windows GNU target，Windows 用 `cargo-zigbuild` 或 mingw-w64。

---

## 四、目录结构

```
.
├── Cargo.toml            # Rust 项目配置（版本 0.2.0）
├── build.rs              # 编译期嵌入前端静态资源
├── src/
│   ├── main.rs           # 入口，注册模块
│   ├── cli.rs            # 命令行参数定义与交互式选择
│   ├── web.rs            # HTTP 路由、任务系统、日志落盘
│   ├── platform/         # 平台判断与前置依赖安装（mod / macos / windows）
│   ├── manager.rs        # 包管理器定义与包名映射
│   ├── tools.rs          # 工具枚举与 Java 版本
│   ├── system.rs         # Xcode CLT / Xcode / Homebrew 安装
│   ├── git.rs / brew_source.rs
│   ├── node.rs / go.rs / java.rs / python.rs
│   ├── versions.rs       # 全量版本列表拉取与缓存
│   ├── uninstall.rs      # 卸载清单、校验、执行
│   ├── update.rs         # 版本管理器自更新
│   └── utils.rs          # 命令执行、dry-run、路径等工具
├── web/
│   ├── src/
│   │   ├── App.vue               # 页面主逻辑：配置、预览、执行、日志
│   │   ├── components/
│   │   │   ├── ConfigForm.vue    # 统一下拉配置台
│   │   │   ├── CommandPreview.vue# 命令预览与确认执行
│   │   │   └── LogPanel.vue      # 日志与历史任务
│   │   ├── storage.js            # localStorage 持久化
│   │   └── style.css
│   └── dist/                     # 前端构建产物（构建时也嵌入二进制）
├── scripts/build-release.sh      # 三平台命令行版打包脚本
├── scripts/build-macos-app.sh    # macOS 桌面应用（.app/.dmg）打包脚本
└── dist-release/                 # 发布产物与 SHA256SUMS
```

---

## 五、环境要求

**使用已发布的 App / 可执行文件：无需 Rust、cargo、Node.js，也无需 `web/dist`。**
页面已编译进二进制，macOS App 双击即可运行。

仅从源码构建 / 打包时需要：

- Rust（含 `rustup`、`cargo`）— 建议 1.85+（edition 2024）
- Node.js 与 npm — 仅前端构建时需要
- `curl` — 版本列表与镜像探测依赖
- 打包 Windows 版时额外需要其一：
  - `cargo-zigbuild` + zig（推荐，国内环境稳定）
  - mingw-w64（`brew install mingw-w64`）

---

## 六、如何运行

### 方式 A：macOS 桌面应用（推荐）

双击 `DevKit.app`，浏览器会自动打开 <http://localhost:8787/>。
换端口：`DEVKIT_PORT=8788 open /path/to/DevKit.app`；退出：在 Dock 中退出 DevKit。
App 内是编译好的二进制，最终用户无需安装 Rust / Node / cargo。

### 方式 B：直接运行已发布的可执行文件

解压对应平台包后：

```bash
# macOS
./devkit --web --port 8787

# Windows（PowerShell 或 CMD）
devkit.exe --web --port 8787
```

浏览器打开 <http://localhost:8787/>。关闭服务在运行窗口按 `Ctrl+C`。

### 方式 C：从源码运行 Web 版

首次需要构建前端（`build.rs` 会把它嵌入二进制）：

```bash
cd web && npm install && npm run build && cd ..
cargo run -- --web --port 8787
```
<!-- cargo run --release -- --web -->
开发时修改前端后只需重新 `npm run build`：静态资源优先从磁盘 `web/dist` 读取，无需重编译后端。

### 方式 D：命令行模式

```bash
# 列出支持的工具和包管理器
cargo run -- --list

# 只打印命令，不改动系统
cargo run -- --dry-run go node

# 安装全部工具（跳过确认）
cargo run -- --all -y

# 指定包管理器与 Java 版本
cargo run -- --package-manager brew --java-version 21 node java
```

命令行可用参数：

| 参数 | 说明 |
| --- | --- |
| `go java node python rust` | 要安装的工具，可多选 |
| `--all` | 安装全部工具 |
| `--package-manager <id>` | `brew` / `port` / `winget` / `scoop` / `chocolatey` |
| `--java-version <17\|21\|25>` | Java LTS 版本，默认 21 |
| `--dry-run` | 只打印命令 |
| `--skip-system` | 跳过系统前置依赖检查 |
| `-y, --yes` | 跳过确认提示 |
| `--web` | 启动 Web 页面 |
| `--port <端口>` | Web 监听端口，默认 8787 |
| `--list` | 列出支持项后退出 |

### 同时验证前后端

```bash
cargo test                          # 后端单元测试
cargo clippy --all-targets -- -D warnings
cd web && npm run build             # 前端生产构建
```

---

## 七、如何打包

### 方式 A：macOS 应用软件（.app / .dmg）

```bash
chmod +x scripts/build-macos-app.sh
./scripts/build-macos-app.sh
# 指定架构：TARGET=aarch64-apple-darwin ./scripts/build-macos-app.sh
```

脚本会构建前端、编译 release 二进制、生成带图标的 `DevKit.app`，并输出 `.dmg`、`.zip` 与校验文件到 `dist-release/`：

```
dist-release/
├── DevKit.app                              # 可直接双击运行
├── DevKit-0.2.0-macos-intel.dmg             # Intel 芯片安装包
├── DevKit-0.2.0-macos-intel.zip
└── DevKit-0.2.0-macos-intel.SHA256SUMS
```

Apple Silicon 机器上产物后缀为 `macos-arm64`。终端用户把 App 拖到“应用程序”即可，不需要 Rust 环境。

### 方式 B：命令行版三平台归档

下面的脚本会构建前端、交叉编译三个平台、生成归档与校验文件，产物输出到 `dist-release/`。

#### 1. 安装编译目标

```bash
rustup target add x86_64-pc-windows-gnu x86_64-apple-darwin aarch64-apple-darwin
```

#### 2. 准备 Windows 交叉编译工具链（二选一）

方案 A（推荐）：

```bash
cargo install cargo-zigbuild
# 下载 zig 后指定路径，或确保 zig 在 PATH 中
ZIG_PATH=/path/to/zig
```

方案 B：

```bash
brew install mingw-w64
# 非标准路径时用 MINGW_BIN=/path/to/bin
```

#### 3. 执行打包

```bash
chmod +x scripts/build-release.sh
./scripts/build-release.sh

# 使用 zig 时需显式传入路径
ZIG_PATH=/path/to/zig ./scripts/build-release.sh
```

#### 4. 产物

```
dist-release/
├── devkit-0.2.0-windows-x64.zip      # Windows x64
├── devkit-0.2.0-macos-intel.tar.gz   # macOS Intel
├── devkit-0.2.0-macos-arm64.tar.gz   # macOS Apple Silicon
└── SHA256SUMS                        # 校验和
```

校验：

```bash
cd dist-release && shasum -a 256 -c SHA256SUMS
```

每个归档内含可执行文件和一份 `README.txt` 启动说明，前端已嵌入二进制，解压即可独立运行。

> 说明：脚本会自动检测 Windows 工具链，优先使用 zigbuild，回退到 mingw-w64；缺少任一方案时会提示并退出。macOS 两个 target 需在 macOS 上构建（Apple SDK 限制）。

---

## 八、数据与日志

所有运行时数据写在用户主目录的 `~/.devkit/`，与项目目录解耦：

| 路径 | 内容 |
| --- | --- |
| `~/.devkit/jobs/<id>.json` | 任务日志与状态，刷新 / 重启后仍可查看 |
| `~/.devkit/versions-<language>.json` | 版本列表缓存 |
| `~/.devkit/xcode-data.json` | Xcode 版本列表缓存 |
| `~/.devkit/git-versions.json` | Git 版本缓存 |

前端的选择状态保存在浏览器 `localStorage`。清除它可恢复默认配置。

---

## 九、主要 HTTP 接口

后端默认监听 `127.0.0.1:8787`。前端只用到以下接口：

| 方法 | 路径 | 用途 |
| --- | --- | --- |
| GET | `/api/status` | 聚合状态（工具检测、源、管理器、安装项） |
| GET/POST | `/api/<lang>/plan` 等 | 各语言的安装、版本切换、切源预览与执行 |
| GET/POST | `/api/system/*/plan\|install` | CLT / Xcode / Homebrew / Git |
| GET/POST | `/api/uninstall/*` | 卸载清单、预览、执行 |
| GET | `/api/uninstall/packages` | 卸载中心清单：工具本体 / Homebrew 包 / 各管理器已装版本，含体积、路径、是否使用中、被依赖关系与扫描告警，并带出环境预检 `preflight` |
| GET | `/api/uninstall/preflight` | 单独重新检测主机终端与命令可达性（页面「重新检测环境」按钮） |
| POST | `/api/uninstall/plan\|execute` | 卸载预览与执行；响应含 `preflight`（终端 / 命令可用性 / 兜底方式）；选中「当前默认版本」时必须带 `confirm_in_use: true`，否则返回 400 |
| GET/POST | `/api/update/*` | 版本管理器更新 |
| GET | `/api/versions/{language}` | 全量可装版本列表 |
| GET | `/api/jobs`、`/api/jobs/{id}` | 历史任务与详情 |
| DELETE | `/api/jobs/{id}` | 删除单条历史日志（内存 + 磁盘）；运行中任务需先取消 |
| DELETE | `/api/jobs` | 一键清空已结束的历史日志，运行中的保留 |
| POST | `/api/jobs/{id}/cancel` | 取消正在执行的任务（终止当前子进程，已完成的步骤不回滚） |

所有写操作默认 `dry_run: true`，需显式传 `false` 才会执行。

---

## 十、已知限制

- Xcode 目前通过 `xcodes` 安装，依赖 Homebrew 作为前置。
- SDKMAN! 要求 Bash 4+，而 macOS 自带的 `/bin/bash` 固定为 3.2。安装 SDKMAN! 时会自动检测并优先使用 Homebrew 的 bash（缺失时先执行 `brew install bash`），无需手动处理。
- SDKMAN! 的候选索引（`sdkman_candidates_api`）**必须走官方 `https://api.sdkman.io/2`**：华为云/清华/中科大/阿里的 `/sdkman/` 只是静态下载目录，不是 API，设为候选索引会让所有版本被判为 `not available`。devkit 已固定使用官方 API，国内加速体现在关闭 healthcheck、以及 Temurin/Jabba 走镜像下载。
- 选择 SDKMAN! + 国内源时，devkit 会按所选镜像幂等写入 `~/.sdkman/etc/config`：`sdkman_bucket_url`、`sdkman_default_candidate_repo`（Temurin 索引）、`sdkman_rosetta_url`（Temurin 下载地址）、`sdkman_candidates_api`（官方 API），并把 `sdkman_curl_max_time` 调到 180、开启续传和重试。网上流传的 `sdkman.api` 键名带点，直接写入会让 shell `source` 配置时报错，因此以注释形式保留；这些 bucket / repo / rosetta 项属于旧版兼容项，现代 SDKMAN 5.x 不读取，SDKMAN 自身下载仍由 broker 跳转（可能落到 GitHub）。需要完全走国内 JDK 包时，建议选 Jabba 或直接安装。切换源时也会重写这些配置。
- SDKMAN! 已废弃 `17-tem` 这类短标识（官方校验返回 invalid），安装时 devkit 会自动把它解析为该大版本的最新完整标识（如 `17.0.20.1+1-tem`）。
- 部分大版本没有 Temurin（`tem`）构建（如已 EOL 的 Java 16，SDKMAN 上只有 OpenJDK `16-open`），devkit 会在版本列表找不到 `-tem` 时，用官方 validate 端点逐个探测 `-open/-zulu/-corretto/...` 等发行版，自动回退到第一个可用的标识（如 `16-tem → 16-open`）。
- nvm 安装 Node 时会显式设置 `NVM_NODEJS_ORG_MIRROR` 指向 npmmirror（`https://npmmirror.com/mirrors/node`），否则默认直连 nodejs.org 在国内极慢。
- gvm 安装 `-B` 二进制时，大版本（如 `1.24`、`1.27`）会自动解析为该系列最新完整补丁版本（如 `1.24.13`、`1.27.5`）：官方镜像只有带补丁号的文件名，`go1.24.darwin-amd64.tar.gz` 会 404。解析使用 Go 官方 `?mode=json&include=all` 完整版本列表，已归档的旧系列也能命中；切换版本同样复用该解析。
- uv 的 CPython 解释器镜像统一走 npmmirror（`https://registry.npmmirror.com/-/binary/python-build-standalone`）：华为云/清华/中科大/阿里的 github-release 路径实测未同步（返回 HTML），会导致 `Invalid gzip header`。该地址同时写入 `uv.toml` 并通过 `UV_PYTHON_INSTALL_MIRROR` 环境变量传入。
- uv 的预构建包最低只到 CPython 3.8；选择 3.5/3.6/3.7 时 `uv python install` 会报 `No download found`。devkit 会在预览和执行时明确提示，并自动回退到 pyenv 源码构建（Windows 无回退，请改用 3.8+）。
- pyenv 镜像必须同时设置 `PYTHON_BUILD_MIRROR_URL_SKIP_CHECKSUM=1`：否则 python-build 会把该变量当作「校验和目录」模式，镜像 404 后静默回落到 python.org。devkit 已按路径替换方式配置，所有 pyenv 下载真正走所选国内镜像。
- **pyenv 依赖预下载（全部走国内源）**：镜像变量只覆盖 python.org，而旧版 CPython 的定义还会引用 readline（GNU）、setuptools / pip（PyPI 旧版 `/packages/source/...` 路径）与 OpenSSL（已 301 到 GitHub）。devkit 会在执行 `pyenv install` 前，把定义里引用的**全部源码包**预下载到 `~/.pyenv/cache` 并校验 SHA256，python-build 随后直接复用缓存、不再联网：
  - CPython 源码：所选镜像 → 华为云 → npmmirror → 中科大 → 官方（阿里云缺 3.2.6 等老版本，清华 `/python` 路径对老版本返回 403）；
  - readline：华为云 / 阿里云 / 清华的 GNU 镜像；
  - setuptools / pip：先查阿里云、华为云的 simple 索引解析出带哈希的真实地址（旧路径在多数镜像已 404），再回退旧路径与官方；
  - OpenSSL：GitHub release 走 gh 加速代理；
  - 下载统一带浏览器 UA（中科大等镜像会拒绝 curl 默认 UA 返回 403）。
- nvm / gvm / SDKMAN! / pyenv 在 Windows 上不可用（页面会自动过滤）。
- Windows 构建产物已通过交叉编译和架构校验，但 PowerShell / winget 相关路径建议在真机确认一次。
- 版本列表依赖外部镜像源，网络不通时会回退到内置兜底列表。
