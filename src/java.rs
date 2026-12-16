//! Java 版本工具专项流程：可选安装 SDKMAN! 或 Jabba，国内镜像优先，支持切版本与切源。
//!
//! 设计要点：
//! - SDKMAN!（仅 macOS / Linux，Windows 需 WSL）通过 SDKMAN_CANDIDATES_API + ~/.sdkman/etc/config
//!   切换到清华 / 中科大 / 阿里云镜像；Jabba（全平台）通过 JABBA_INDEX 换索引，安装脚本走 gh 代理；
//! - 两个工具本体都用官方地址 + 国内加速代理依次尝试；
//! - devkit 自己管理 shell 配置块（带标记），切源时幂等替换，卸载时可精确清理；
//! - 严格按用户主动选择执行：版本工具、下载源、安装方式都必选，首次访问无默认值；
//! - 项目级自动切换：SDKMAN! 用 .sdkmanrc，Jabba 用 .jabbarc，在预览里给出示例。

use crate::manager::PackageManager;
use crate::utils::{self, is_dry_run};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// GitHub 加速代理，顺序尝试；首个成功即返回。
const GH_PROXIES: [&str; 3] = [
    "https://gh-proxy.com/",
    "https://ghproxy.net/",
    "https://ghfast.top/",
];

const SDKMAN_INSTALLER: &str = "https://get.sdkman.io";
/// SDKMAN 候选索引 API 必须指向真正实现该协议的服务。
/// 国内镜像站的 `/sdkman/` 只是静态文件目录，不能当 Candidates API 用。
const SDKMAN_OFFICIAL_API: &str = "https://api.sdkman.io/2";
const JABBA_INSTALLER: &str = "https://github.com/shyiko/jabba/raw/master/install.sh";

/// 国内镜像站的 SDKMAN 静态目录（不是 Candidates API，仅用于兼容项）。
const SDKMAN_BUCKET_HUAWEI: &str = "https://repo.huaweicloud.com/sdkman";
const SDKMAN_BUCKET_TUNA: &str = "https://mirrors.tuna.tsinghua.edu.cn/sdkman";
const SDKMAN_BUCKET_ALIYUN: &str = "https://mirrors.aliyun.com/sdkman";
const SDKMAN_BUCKET_USTC: &str = "https://mirrors.ustc.edu.cn/sdkman";
const JABBA_INSTALLER_PS: &str = "https://github.com/shyiko/jabba/raw/master/install.ps1";

/// 一个下载源同时决定：SDKMAN 的候选索引 API、Jabba 的远程索引、Temurin 下载镜像。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JavaMirror {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    /// SDKMAN_CANDIDATES_API 与 ~/.sdkman/etc/config 的 sdkman_candidates_api 值。
    /// 必须是真正实现 SDKMAN 候选 API 的地址（目前只有官方 API）。
    pub sdkman_api: &'static str,
    /// 写入 sdkman_bucket_url 的国内静态目录（兼容旧版/第三方脚本）。
    pub sdkman_bucket_url: &'static str,
    /// 写入 sdkman_default_candidate_repo 的 Temurin 索引地址（兼容项）。
    pub sdkman_default_candidate_repo: &'static str,
    /// 写入 sdkman_rosetta_url 的 Temurin 下载地址前缀（兼容项）。
    pub sdkman_rosetta_url: &'static str,
    /// JABBA_INDEX 值：国内源用 gh 代理包裹的社区索引，官方源用官方地址。
    pub jabba_index: &'static str,
    /// Temurin / Adoptium 下载镜像，用于说明与自定义 URL 示例。
    pub adoptium: &'static str,
    pub recommended: bool,
}

pub const MIRRORS: [JavaMirror; 5] = [
    JavaMirror {
        id: "huawei",
        label: "华为云镜像",
        description: "Adoptium 走华为云；SDKMAN 候选索引必须走官方 API（国内镜像站只提供静态文件，不是 API）",
        // 国内镜像站的 /sdkman/ 是静态下载目录，不是 SDKMAN Candidates API：
        // 设为 candidates_api 会让 SDKMAN 的 validate/版本列表请求拿到 HTML，判定所有版本 invalid。
        // SDKMAN 候选索引固定走官方 API（体积极小、国内可直连），加速体现在 Adoptium/Jabba 下载侧。
        sdkman_api: SDKMAN_OFFICIAL_API,
        sdkman_bucket_url: SDKMAN_BUCKET_HUAWEI,
        sdkman_default_candidate_repo: "https://repo.huaweicloud.com/adoptium/releases/index.json",
        sdkman_rosetta_url: "https://repo.huaweicloud.com/adoptium/releases/download",
        jabba_index: "https://gh-proxy.com/https://github.com/typelevel/jdk-index/raw/main/index.json",
        adoptium: "https://repo.huaweicloud.com/adoptium",
        recommended: true,
    },
    JavaMirror {
        id: "tsinghua",
        label: "清华 TUNA 镜像",
        description: "Adoptium 走清华镜像；SDKMAN 候选索引固定走官方 API（清华 /sdkman/ 是静态目录，非 API）",
        sdkman_api: SDKMAN_OFFICIAL_API,
        sdkman_bucket_url: SDKMAN_BUCKET_TUNA,
        sdkman_default_candidate_repo: "https://mirrors.tuna.tsinghua.edu.cn/Adoptium/releases/index.json",
        sdkman_rosetta_url: "https://mirrors.tuna.tsinghua.edu.cn/Adoptium/releases/download",
        jabba_index: "https://gh-proxy.com/https://github.com/typelevel/jdk-index/raw/main/index.json",
        adoptium: "https://mirrors.tuna.tsinghua.edu.cn/Adoptium",
        recommended: false,
    },
    JavaMirror {
        id: "aliyun",
        label: "阿里云镜像",
        description: "Adoptium 走阿里云镜像；SDKMAN 候选索引固定走官方 API（阿里云 /sdkman/ 非 API）",
        sdkman_api: SDKMAN_OFFICIAL_API,
        sdkman_bucket_url: SDKMAN_BUCKET_ALIYUN,
        sdkman_default_candidate_repo: "https://mirrors.aliyun.com/Adoptium/releases/index.json",
        sdkman_rosetta_url: "https://mirrors.aliyun.com/Adoptium/releases/download",
        jabba_index: "https://gh-proxy.com/https://github.com/typelevel/jdk-index/raw/main/index.json",
        adoptium: "https://mirrors.aliyun.com/Adoptium",
        recommended: false,
    },
    JavaMirror {
        id: "ustc",
        label: "中科大镜像",
        description: "Adoptium 走中科大镜像；SDKMAN 候选索引固定走官方 API（USTC /sdkman/ 非 API）",
        sdkman_api: SDKMAN_OFFICIAL_API,
        sdkman_bucket_url: SDKMAN_BUCKET_USTC,
        // USTC 的目录是小写 /adoptium/；用大写会 404。
        sdkman_default_candidate_repo: "https://mirrors.ustc.edu.cn/adoptium/releases/index.json",
        sdkman_rosetta_url: "https://mirrors.ustc.edu.cn/adoptium/releases/download",
        jabba_index: "https://ghproxy.net/https://github.com/typelevel/jdk-index/raw/main/index.json",
        adoptium: "https://mirrors.ustc.edu.cn/Adoptium",
        recommended: false,
    },
    JavaMirror {
        id: "official",
        label: "官方源（海外）",
        description: "api.sdkman.io + GitHub 官方索引；适合可直连海外的网络",
        sdkman_api: SDKMAN_OFFICIAL_API,
        sdkman_bucket_url: SDKMAN_OFFICIAL_API,
        sdkman_default_candidate_repo: "https://api.adoptium.net/v3/assets/latest",
        sdkman_rosetta_url: "https://github.com/adoptium/temurin-binaries/releases/download",
        // shyiko 官方索引停留在 JDK 8/16，没有 temurin；统一用社区维护的 jdk-index。
        jabba_index: "https://github.com/typelevel/jdk-index/raw/main/index.json",
        adoptium: "https://api.adoptium.net",
        recommended: false,
    },
];

pub fn mirror(id: &str) -> Option<JavaMirror> {
    MIRRORS.iter().copied().find(|item| item.id == id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JavaManager {
    /// 不使用版本工具，直接用包管理器安装 Temurin JDK。
    Direct,
    Sdkman,
    Jabba,
}

impl JavaManager {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "direct" => Some(Self::Direct),
            "sdkman" => Some(Self::Sdkman),
            "jabba" => Some(Self::Jabba),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Sdkman => "sdkman",
            Self::Jabba => "jabba",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Direct => "不安装（仅官方 Temurin JDK）",
            Self::Sdkman => "SDKMAN!",
            Self::Jabba => "Jabba",
        }
    }

    pub fn supported(self) -> bool {
        match self {
            // SDKMAN 是 shell 脚本，原生不支持 Windows PowerShell / CMD。
            Self::Sdkman => !cfg!(target_os = "windows"),
            _ => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallMethod {
    /// 国内代理下载官方安装脚本（推荐）。
    Proxy,
    /// 官方地址直连下载安装脚本。
    Direct,
}

impl InstallMethod {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "proxy" => Some(Self::Proxy),
            "direct" => Some(Self::Direct),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Proxy => "proxy",
            Self::Direct => "direct",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct JavaPlan {
    pub manager: String,
    pub version_manager: String,
    pub java_version: u32,
    /// 发行版标识覆盖值，如 21.0.5-tem / temurin@21；为空则按版本工具自动生成。
    #[serde(default)]
    pub dist_version: Option<String>,
    /// 用户主动选择的下载源 id，无默认。
    #[serde(default)]
    pub mirror: Option<String>,
    /// 工具本体安装方式：proxy / direct，默认 proxy。
    #[serde(default)]
    pub install_method: Option<String>,
    /// 顶部网络环境：overseas 走官方直连，其余（国内/缺省）走 gh 加速代理。
    #[serde(default)]
    pub network: Option<String>,
    #[serde(default)]
    pub skip_system: bool,
}

#[derive(Deserialize)]
pub struct JavaRequest {
    #[serde(flatten)]
    pub plan: JavaPlan,
    #[serde(default)]
    pub dry_run: bool,
}

impl JavaPlan {
    fn overseas(&self) -> bool {
        utils::is_overseas(self.network.as_deref())
    }

    fn version_manager(&self) -> Result<JavaManager> {
        JavaManager::parse(&self.version_manager)
            .ok_or_else(|| anyhow::anyhow!("未知的版本工具：{}", self.version_manager))
    }

    fn mirror(&self) -> Result<JavaMirror> {
        let id = self
            .mirror
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("请先主动选择 Java 下载源"))?;
        mirror(id).ok_or_else(|| anyhow::anyhow!("未知的 Java 下载源：{id}"))
    }

    fn install_method(&self) -> InstallMethod {
        self.install_method
            .as_deref()
            .and_then(InstallMethod::parse)
            .unwrap_or(InstallMethod::Proxy)
    }
}

#[derive(Serialize)]
pub struct PlanInfo {
    pub description: String,
    pub features: Vec<String>,
    pub commands: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Serialize)]
pub struct ManagerOption {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub installed: bool,
    pub supported: bool,
    pub recommended: bool,
}

#[derive(Serialize)]
pub struct MirrorOption {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub sdkman_api: &'static str,
    pub jabba_index: &'static str,
    pub recommended: bool,
}

#[derive(Serialize)]
pub struct MethodOption {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub recommended: bool,
}

#[derive(Serialize)]
pub struct StatusInfo {
    pub managers: Vec<ManagerOption>,
    pub mirrors: Vec<MirrorOption>,
    pub install_methods: Vec<MethodOption>,
    pub direct_java_installed: bool,
    pub sdkman_installed: bool,
    pub jabba_installed: bool,
    pub current_java: String,
}

pub fn sdkman_init_path() -> Option<PathBuf> {
    utils::home_dir()
        .ok()
        .map(|home| home.join(".sdkman").join("bin").join("sdkman-init.sh"))
}

pub fn jabba_binary_path() -> Option<PathBuf> {
    utils::home_dir().ok().map(|home| {
        #[cfg(target_os = "windows")]
        {
            home.join(".jabba").join("bin").join("jabba.exe")
        }
        #[cfg(not(target_os = "windows"))]
        {
            home.join(".jabba").join("bin").join("jabba")
        }
    })
}

fn sdkman_installed() -> bool {
    sdkman_init_path().is_some_and(|path| path.is_file())
}

fn jabba_installed() -> bool {
    utils::command_exists("jabba") || jabba_binary_path().is_some_and(|path| path.is_file())
}

/// 确保 jabba 二进制可执行。
///
/// 部分代理/解压方式会把 `~/.jabba/bin/jabba` 落成 644（无 x 位），
/// 直接 `jabba install` 会报 `Permission denied (os error 13)`。
/// 安装脚本正常会 chmod +x，但被中断或走了镜像时可能遗漏，这里兜底修复。
fn ensure_jabba_executable() -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Some(path) = jabba_binary_path()
            && path.is_file()
        {
            let mut perms = fs::metadata(&path)
                .with_context(|| format!("读取 {} 权限失败", path.display()))?
                .permissions();
            let mode = perms.mode();
            if mode & 0o111 == 0 {
                perms.set_mode(mode | 0o755);
                fs::set_permissions(&path, perms)
                    .with_context(|| format!("修复 {} 执行权限失败", path.display()))?;
                utils::success(&format!("已修复 {} 的执行权限（chmod +x）", path.display()));
            }
        }
    }
    Ok(())
}

fn current_java_version() -> String {
    let output = std::process::Command::new("java").arg("-version").output();
    match output {
        Ok(output) => {
            let text = String::from_utf8_lossy(&output.stderr);
            text.lines()
                .next()
                .map(|line| line.trim().to_string())
                .unwrap_or_default()
        }
        _ => String::new(),
    }
}

pub fn status_info() -> StatusInfo {
    let sdkman_on = sdkman_installed();
    let jabba_on = jabba_installed();
    StatusInfo {
        managers: vec![
            ManagerOption {
                id: JavaManager::Direct.id(),
                label: JavaManager::Direct.label(),
                description: "直接用所选包管理器安装 Eclipse Temurin JDK，不引入版本工具",
                installed: utils::command_exists("java"),
                supported: true,
                recommended: false,
            },
            // Jabba 为首选：JDK 从国内可直连的索引/镜像下载，不经过 SDKMAN broker → GitHub。
            ManagerOption {
                id: JavaManager::Jabba.id(),
                label: JavaManager::Jabba.label(),
                description: "首选推荐：Go 编写、原生跨平台（含 Windows），JDK 走国内索引/镜像，命令类 nvm；.jabbarc 支持项目级切换",
                installed: jabba_on,
                supported: true,
                recommended: true,
            },
            // SDKMAN 降为次选：候选索引必须走官方 API，JDK 下载经 broker 跳 GitHub，国内通常很慢。
            ManagerOption {
                id: JavaManager::Sdkman.id(),
                label: JavaManager::Sdkman.label(),
                description: "次选：可同时管理 Maven / Gradle 与 .sdkmanrc；但国内 JDK 下载经 broker 跳 GitHub 较慢，Windows 需 WSL",
                installed: sdkman_on,
                supported: JavaManager::Sdkman.supported(),
                recommended: false,
            },
        ],
        mirrors: MIRRORS
            .iter()
            .map(|item| MirrorOption {
                id: item.id,
                label: item.label,
                description: item.description,
                sdkman_api: item.sdkman_api,
                jabba_index: item.jabba_index,
                recommended: item.recommended,
            })
            .collect(),
        install_methods: vec![
            MethodOption {
                id: InstallMethod::Proxy.id(),
                label: "国内代理加速（推荐）",
                description: "官方脚本 + gh-proxy.com / ghproxy.net / ghfast.top 多代理依次尝试",
                recommended: true,
            },
            MethodOption {
                id: InstallMethod::Direct.id(),
                label: "官方地址直连",
                description: "直接从官方地址下载安装脚本，适合可直连海外的网络",
                recommended: false,
            },
        ],
        direct_java_installed: utils::command_exists("java"),
        sdkman_installed: sdkman_on,
        jabba_installed: jabba_on,
        current_java: current_java_version(),
    }
}

/// 发行版标识：用户可覆盖，否则按版本工具与 Java 主版本生成。
fn dist_version(request: &JavaRequest, manager: JavaManager) -> String {
    if let Some(value) = request.plan.dist_version.as_deref() {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let version = request.plan.java_version;
    match manager {
        // 短标识 {major}-tem 会在执行前由 resolve_sdkman_identifier() 解析成完整标识。
        JavaManager::Sdkman => format!("{version}-tem"),
        // Jabba CLI 把社区索引里的 vendor 键 `jdk@temurin` 映射为 `temurin@` 别名，
        // 因此安装标识就是 temurin@17（实测有效）；jdk@temurin@17 反而无效。
        JavaManager::Jabba | JavaManager::Direct => format!("temurin@{version}"),
    }
}

/// 校验请求并返回解析后的版本工具、下载源、安装方式与规范化标识。
pub fn validate(request: &JavaRequest) -> Result<(JavaManager, JavaMirror, InstallMethod, String)> {
    let manager = PackageManager::parse_id(&request.plan.manager)
        .with_context(|| format!("未知的包管理器：{}", request.plan.manager))?;
    let valid = (manager.is_macos() && cfg!(target_os = "macos"))
        || (manager.is_windows() && cfg!(target_os = "windows"));
    if !valid {
        bail!("包管理器 {} 不适用于当前系统", manager.label());
    }
    // 放宽到 Adoptium 提供的全部大版本；LTS 仍推荐但不强制，用户可按拉取到的版本列表选择。
    if !(8..=27).contains(&request.plan.java_version) {
        bail!("Java 大版本需在 8 ~ 27 之间");
    }

    let version_manager = request.plan.version_manager()?;
    if !version_manager.supported() {
        bail!(
            "版本工具 {} 不支持当前系统（Windows 请使用 Jabba 或在 WSL 中使用 SDKMAN!）",
            version_manager.label()
        );
    }
    let mirror = request.plan.mirror()?;
    let install_method = request.plan.install_method();
    let dist = dist_version(request, version_manager);
    Ok((version_manager, mirror, install_method, dist))
}

/// 工具本体脚本地址：海外只给官方直连；国内代理优先、官方兜底。
fn proxy_urls(raw: &str, overseas: bool) -> Vec<String> {
    if overseas {
        return vec![raw.to_string()];
    }
    let mut urls: Vec<String> = GH_PROXIES
        .iter()
        .map(|proxy| format!("{proxy}{raw}"))
        .collect();
    urls.push(raw.to_string());
    urls
}

fn shell_profile() -> Result<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        Ok(utils::home_dir()?
            .join("Documents")
            .join("PowerShell")
            .join("Microsoft.PowerShell_profile.ps1"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let shell = std::env::var("SHELL").unwrap_or_default();
        Ok(utils::home_dir()?.join(if shell.ends_with("zsh") {
            ".zshrc"
        } else {
            ".bashrc"
        }))
    }
}

fn replace_block(existing: &str, start: &str, end: &str, block: &str) -> String {
    let mut result = existing.trim_end().to_string();
    while let Some(begin) = result.find(start) {
        let tail = &result[begin + start.len()..];
        if let Some(relative_end) = tail.find(end) {
            let finish = begin + start.len() + relative_end + end.len();
            let mut next = String::new();
            next.push_str(result[..begin].trim_end());
            next.push('\n');
            next.push_str(&result[finish..]);
            result = next.trim_end().to_string();
        } else {
            break;
        }
    }
    result.push_str("\n\n");
    result.push_str(block);
    result.push('\n');
    result
}

/// 每种版本工具对应独立的 shell 块标记，互不覆盖。
fn block_marker(manager: JavaManager) -> (&'static str, &'static str) {
    match manager {
        JavaManager::Direct => ("# >>> devkit java env >>>", "# <<< devkit java env <<<"),
        JavaManager::Sdkman => (
            "# >>> devkit java sdkman >>>",
            "# <<< devkit java sdkman <<<",
        ),
        JavaManager::Jabba => ("# >>> devkit java jabba >>>", "# <<< devkit java jabba <<<"),
    }
}

fn shell_block(manager: JavaManager, mirror: JavaMirror) -> Vec<String> {
    let (start, end) = block_marker(manager);
    let mut lines = vec![start.to_string()];
    match manager {
        JavaManager::Direct => {
            #[cfg(not(target_os = "windows"))]
            lines.push(
                "# Temurin JDK 由包管理器安装，JAVA_HOME 由各项目或 IDE 自行指定".to_string(),
            );
            #[cfg(target_os = "windows")]
            lines.push(
                "# Temurin JDK 由包管理器安装，JAVA_HOME 由各项目或 IDE 自行指定".to_string(),
            );
        }
        JavaManager::Sdkman => {
            #[cfg(not(target_os = "windows"))]
            {
                lines.push("export SDKMAN_DIR=\"$HOME/.sdkman\"".to_string());
                lines.push(format!(
                    "export SDKMAN_CANDIDATES_API=\"{}\"",
                    mirror.sdkman_api
                ));
                lines.push(
                    "[[ -s \"$SDKMAN_DIR/bin/sdkman-init.sh\" ]] && source \"$SDKMAN_DIR/bin/sdkman-init.sh\""
                        .to_string(),
                );
            }
            #[cfg(target_os = "windows")]
            {
                lines.push("# SDKMAN! 不支持原生 Windows，请在 WSL 中使用".to_string());
            }
        }
        JavaManager::Jabba => {
            #[cfg(not(target_os = "windows"))]
            {
                lines.push("export JABBA_HOME=\"$HOME/.jabba\"".to_string());
                lines.push(format!("export JABBA_INDEX=\"{}\"", mirror.jabba_index));
                lines.push(
                    "[ -s \"$JABBA_HOME/jabba.sh\" ] && . \"$JABBA_HOME/jabba.sh\"".to_string(),
                );
            }
            #[cfg(target_os = "windows")]
            {
                lines.push("$env:JABBA_HOME=\"$env:USERPROFILE\\.jabba\"".to_string());
                lines.push(format!("$env:JABBA_INDEX=\"{}\"", mirror.jabba_index));
                lines.push(
                    "if (Test-Path \"$env:JABBA_HOME\\jabba.ps1\") { . \"$env:JABBA_HOME\\jabba.ps1\" }"
                        .to_string(),
                );
            }
        }
    }
    lines.push(end.to_string());
    lines
}

/// 把 devkit 管理的 shell 块写入配置；只替换对应工具的块，不动用户其它配置。
fn configure_shell(manager: JavaManager, mirror: JavaMirror) -> Result<()> {
    let profile = shell_profile()?;
    let (start, end) = block_marker(manager);
    let lines = shell_block(manager, mirror);

    if is_dry_run() {
        utils::info(&format!("[dry-run] 将写入 {}：", profile.display()));
        for line in &lines {
            utils::info(&format!("    {line}"));
        }
        return Ok(());
    }
    let existing = fs::read_to_string(&profile).unwrap_or_default();
    let updated = replace_block(&existing, start, end, &lines.join("\n"));
    if let Some(parent) = profile.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&profile, updated)
        .with_context(|| format!("无法写入 shell 配置 {}", profile.display()))?;
    utils::success(&format!(
        "已配置 {}（{}）",
        profile.display(),
        manager.label()
    ));
    Ok(())
}

/// SDKMAN! 的 ~/.sdkman/etc/config 是 shell 脚本，会被 `source`；键名必须是合法
/// shell 变量。带点的旧键（如 `sdkman.api`）只能以注释形式保留，否则每次开终端
/// 都会报 `sdkman.api: command not found`。
#[derive(Debug, Clone, Copy)]
struct SdkmanConfigEntry<'a> {
    key: &'a str,
    value: &'a str,
    /// 旧版/第三方文档里的兼容项，现代 SDKMAN 5.x 不读取；写成注释避免污染 shell。
    legacy_commented: bool,
}

/// 按用户所选下载源生成要写入 SDKMAN 配置文件的条目。
///
/// 注意：`sdkman_candidates_api` 必须是官方 API；国内镜像站的 `/sdkman/` 不是
/// Candidates API，写成镜像地址会让所有版本被判为 invalid（此前已踩过坑）。
/// bucket / default_candidate_repo / rosetta_url 是网上流传的兼容项，现代
/// SDKMAN 5.x 并不读取，这里按用户所选镜像写入，便于旧版或第三方脚本使用。
fn sdkman_config_entries(mirror: JavaMirror) -> Vec<SdkmanConfigEntry<'static>> {
    vec![
        SdkmanConfigEntry {
            key: "sdkman_bucket_url",
            value: mirror.sdkman_bucket_url,
            legacy_commented: false,
        },
        SdkmanConfigEntry {
            key: "sdkman.api",
            value: mirror.sdkman_bucket_url,
            legacy_commented: true,
        },
        SdkmanConfigEntry {
            key: "sdkman_default_candidate_repo",
            value: mirror.sdkman_default_candidate_repo,
            legacy_commented: false,
        },
        SdkmanConfigEntry {
            key: "sdkman_rosetta_url",
            value: mirror.sdkman_rosetta_url,
            legacy_commented: false,
        },
        // 真正生效的候选索引：必须是官方 API。
        SdkmanConfigEntry {
            key: "sdkman_candidates_api",
            value: mirror.sdkman_api,
            legacy_commented: false,
        },
        // 国内网络下增大超时并开启续传，减少大 JDK 包下载中断。
        SdkmanConfigEntry {
            key: "sdkman_curl_connect_timeout",
            value: "10",
            legacy_commented: false,
        },
        SdkmanConfigEntry {
            key: "sdkman_curl_max_time",
            value: "180",
            legacy_commented: false,
        },
        SdkmanConfigEntry {
            key: "sdkman_curl_retry",
            value: "3",
            legacy_commented: false,
        },
        SdkmanConfigEntry {
            key: "sdkman_curl_retry_max_time",
            value: "60",
            legacy_commented: false,
        },
        SdkmanConfigEntry {
            key: "sdkman_curl_continue",
            value: "true",
            legacy_commented: false,
        },
        SdkmanConfigEntry {
            key: "sdkman_checksum_enable",
            value: "true",
            legacy_commented: false,
        },
        SdkmanConfigEntry {
            key: "sdkman_healthcheck_enable",
            value: "false",
            legacy_commented: false,
        },
    ]
}

fn render_sdkman_config_line(entry: &SdkmanConfigEntry<'_>) -> String {
    if entry.legacy_commented {
        format!(
            "# {}={}  # 兼容项：键名带点不能直接 source，现代 SDKMAN 也不读取",
            entry.key, entry.value
        )
    } else {
        format!("{}={}", entry.key, entry.value)
    }
}

/// 幂等写入 ~/.sdkman/etc/config：只替换 devkit 管理的键，保留用户其它配置。
fn set_sdkman_configs(entries: &[SdkmanConfigEntry<'_>]) -> Result<()> {
    let home = utils::home_dir()?;
    let dir = home.join(".sdkman").join("etc");
    let file = dir.join("config");
    if is_dry_run() {
        utils::info(&format!("[dry-run] 将在 {} 写入：", file.display()));
        for entry in entries {
            utils::info(&format!("    {}", render_sdkman_config_line(entry)));
        }
        return Ok(());
    }
    fs::create_dir_all(&dir)?;
    let existing = fs::read_to_string(&file).unwrap_or_default();
    let mut lines: Vec<String> = existing
        .lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            !entries.iter().any(|entry| {
                trimmed.starts_with(&format!("{}=", entry.key))
                    || trimmed.starts_with(&format!("# {}=", entry.key))
            })
        })
        .map(|line| line.to_string())
        .collect();
    for entry in entries {
        lines.push(render_sdkman_config_line(entry));
    }
    fs::write(&file, format!("{}\n", lines.join("\n")))
        .with_context(|| format!("无法写入 {}", file.display()))?;
    utils::success(&format!(
        "已配置 {}（{} 项）",
        file.display(),
        entries.len()
    ));
    Ok(())
}

/// 按所选镜像一次性写入 SDKMAN 的候选 API、国内镜像兼容项和网络参数。
fn configure_sdkman_mirror(mirror: JavaMirror) -> Result<()> {
    set_sdkman_configs(&sdkman_config_entries(mirror))
}

fn install_sdkman(mirror: JavaMirror, method: InstallMethod, overseas: bool) -> Result<()> {
    if sdkman_installed() {
        utils::info("SDKMAN! 已安装，跳过工具安装");
    } else {
        if cfg!(target_os = "windows") {
            bail!("SDKMAN! 不支持原生 Windows，请使用 Jabba 或在 WSL 中安装");
        }
        utils::step(&format!(
            "安装 SDKMAN!（方式：{}）",
            if overseas {
                "海外官方直连"
            } else {
                match method {
                    InstallMethod::Proxy => "国内代理加速",
                    InstallMethod::Direct => "官方地址直连",
                }
            }
        ));
        let script = utils::temp_path("sdkman-install.sh");
        // get.sdkman.io 不是 GitHub 资源，代理对它无意义，脚本本身直连下载即可。
        // 注意：SDKMAN_CANDIDATES_API 必须是官方 API，不能用国内镜像站的静态目录；
        // 国内加速体现在关闭 healthcheck、以及后续 Temurin/Jabba 走镜像下载。
        utils::download_file(&format!("{SDKMAN_INSTALLER}?rcupdate=false"), &script)?;
        utils::info("SDKMAN! 安装脚本下载完成");
        let script_path = script.to_string_lossy().to_string();
        let bash = crate::bash::sdkman_bash()?;
        // SDKMAN 安装脚本检测到 http(s)_proxy 会以"网络不可达"为由拒绝下载 native 组件；
        // 此处统一清空代理，让它直连所选的国内镜像。
        let envs: Vec<(&str, &str)> = vec![
            ("SDKMAN_CANDIDATES_API", mirror.sdkman_api),
            ("http_proxy", ""),
            ("https_proxy", ""),
            ("HTTP_PROXY", ""),
            ("HTTPS_PROXY", ""),
            ("ALL_PROXY", ""),
            ("all_proxy", ""),
        ];
        utils::run_command_env(&bash, &[script_path.as_str()], &envs)?;
    }
    // 镜像配置一律按用户本次所选源重写，确保国内镜像真正生效。
    configure_sdkman_mirror(mirror)?;
    configure_shell(JavaManager::Sdkman, mirror)?;
    Ok(())
}

fn install_jabba(mirror: JavaMirror, method: InstallMethod, overseas: bool) -> Result<()> {
    if jabba_installed() {
        utils::info("Jabba 已安装，跳过工具安装");
    } else {
        utils::step(&format!(
            "安装 Jabba（方式：{}）",
            if overseas {
                "海外官方直连"
            } else {
                match method {
                    InstallMethod::Proxy => "国内代理加速",
                    InstallMethod::Direct => "官方地址直连",
                }
            }
        ));
        #[cfg(target_os = "windows")]
        {
            let script = utils::temp_path("jabba-install.ps1");
            let urls = if overseas {
                vec![JABBA_INSTALLER_PS.to_string()]
            } else {
                proxy_urls(JABBA_INSTALLER_PS, false)
            };
            let used = utils::download_file_with_fallback(&urls, &script)?;
            utils::info(&format!("Jabba 安装脚本下载通道：{used}"));
            let script_path = script.to_string_lossy().to_string();
            // Windows 默认执行策略（Restricted/RemoteSigned）会拒绝运行下载的 .ps1，
            // 必须显式 Bypass，否则 JABBA 安装脚本直接被拦，表现为"安装不成功"。
            utils::run_command(
                "powershell",
                &[
                    "-NoProfile",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                    script_path.as_str(),
                ],
            )?;
        }
        #[cfg(not(target_os = "windows"))]
        {
            let script = utils::temp_path("jabba-install.sh");
            let urls = if overseas {
                vec![JABBA_INSTALLER.to_string()]
            } else {
                proxy_urls(JABBA_INSTALLER, false)
            };
            let used = utils::download_file_with_fallback(&urls, &script)?;
            utils::info(&format!("Jabba 安装脚本下载通道：{used}"));
            let script_path = script.to_string_lossy().to_string();
            utils::run_command("/bin/bash", &[script_path.as_str()])?;
        }
    }
    // 兜底修复执行权限：镜像/代理下载或被中断的安装脚本可能漏掉 chmod +x。
    ensure_jabba_executable()?;
    configure_shell(JavaManager::Jabba, mirror)?;
    Ok(())
}

/// 把 SDKMAN 短标识（`17-tem` / `21-tem`）解析成官方认可的完整标识（`17.0.20.1+1-tem`）。
/// SDKMAN 已废弃短标识：`candidates/validate/java/17-tem/darwinx64` 返回 invalid，
/// 因此 `sdk install java 17-tem` 会报 "is not available"。这里从官方版本列表里
/// 找到该大版本下第一个 `-tem` 的完整标识；解析失败则保留原值（不阻断执行）。
fn sdkman_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "win64"
    } else if cfg!(target_arch = "aarch64") {
        "darwinarm64"
    } else {
        "darwinx64"
    }
}

/// 用 SDKMAN 官方 validate 端点判断标识是否可安装（返回 valid / invalid）。
fn sdkman_identifier_valid(identifier: &str) -> bool {
    let url = format!(
        "{SDKMAN_OFFICIAL_API}/candidates/validate/java/{identifier}/{}",
        sdkman_platform()
    );
    let Ok(output) = std::process::Command::new("curl")
        .args(["-fsSL", "--connect-timeout", "5", "--max-time", "12", &url])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    String::from_utf8_lossy(&output.stdout).trim() == "valid"
}

fn resolve_sdkman_identifier(dist: &str) -> String {
    let Some((major, vendor)) = dist.split_once('-') else {
        return dist.to_string();
    };
    // 只处理形如「纯大版本-厂商」的短标识；已是完整标识（含多个点）则跳过。
    if major.parse::<u32>().is_err() || !vendor.eq_ignore_ascii_case("tem") {
        return dist.to_string();
    }
    let platform = sdkman_platform();
    let url = format!(
        "{SDKMAN_OFFICIAL_API}/candidates/java/{platform}/versions/list?current=&installed="
    );
    let output = match std::process::Command::new("curl")
        .args(["-fsSL", "--connect-timeout", "5", "--max-time", "15", &url])
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return dist.to_string(),
    };
    let text = String::from_utf8_lossy(&output.stdout);
    // 表格行形如： `|     | 17.0.20.1+1        | 17.0.20.1+1-tem`
    // 取最后一段完整标识，前缀匹配 `{major}.` 且以 `-tem` 结尾。
    let prefix = format!("{major}.");
    for line in text.lines() {
        for field in line.split('|') {
            let field = field.trim();
            if field.starts_with(&prefix) && field.to_ascii_lowercase().ends_with("-tem") {
                utils::info(&format!("已将短标识 {dist} 解析为完整标识 {field}"));
                return field.to_string();
            }
        }
    }
    // 该大版本没有 Temurin 构建（如 EOL 的 Java 16）：SDKMAN 上只有 -open 等其它厂商。
    // versions/list 只列近期版本，EOL 版本不在列表里但仍可安装，故用 validate 端点逐个探测回退。
    for candidate in [
        format!("{major}-open"),
        format!("{major}-zulu"),
        format!("{major}-sem"),
        format!("{major}-corretto"),
        format!("{major}-microsoft"),
        format!("{major}-liberica"),
        format!("{major}-dragon"),
        format!("{major}-jbr"),
        format!("{major}-graal"),
    ] {
        if sdkman_identifier_valid(&candidate) {
            utils::info(&format!(
                "{dist} 无可用的 Temurin 构建，已回退到可用的发行版标识 {candidate}"
            ));
            return candidate;
        }
    }
    dist.to_string()
}

fn install_jdk_with_sdkman(dist: &str, mirror: JavaMirror) -> Result<()> {
    utils::step(&format!(
        "安装 JDK {dist}（SDKMAN!，镜像 {}）",
        mirror.label
    ));
    if cfg!(target_os = "windows") {
        utils::warn("SDKMAN! 不支持原生 Windows，跳过 JDK 安装命令");
        return Ok(());
    }
    // 短标识（如 17-tem）已被 SDKMAN 判为 invalid，执行前解析为完整标识。
    let resolved = resolve_sdkman_identifier(dist);
    let script = format!(
        "export SDKMAN_CANDIDATES_API=\"{}\"; source \"$HOME/.sdkman/bin/sdkman-init.sh\" && sdk install java {resolved} && sdk default java {resolved} && java -version",
        mirror.sdkman_api
    );
    let bash = crate::bash::sdkman_bash()?;
    utils::run_command(&bash, &["-c", &script])?;
    Ok(())
}

fn install_jdk_with_jabba(dist: &str, mirror: JavaMirror) -> Result<()> {
    utils::step(&format!("安装 JDK {dist}（Jabba，索引 {}）", mirror.label));
    let envs = [("JABBA_INDEX", mirror.jabba_index)];
    utils::run_command_env("jabba", &["install", dist], &envs)?;
    utils::run_command_env("jabba", &["alias", "default", dist], &envs)?;
    utils::run_command("java", &["-version"])?;
    Ok(())
}

fn install_jdk_direct(request: &JavaRequest, mirror: JavaMirror) -> Result<()> {
    let manager = PackageManager::parse_id(&request.plan.manager)
        .with_context(|| format!("未知的包管理器：{}", request.plan.manager))?;
    utils::step(&format!(
        "通过 {} 安装 Temurin JDK {}（镜像说明：{}）",
        manager.label(),
        request.plan.java_version,
        mirror.adoptium
    ));
    crate::platform::install_tool(manager, crate::tools::Tool::Java)?;
    utils::run_command("java", &["-version"])?;
    Ok(())
}

/// 一键安装并配置。
pub fn setup(request: &JavaRequest) -> Result<()> {
    let (version_manager, mirror, method, dist) = validate(request)?;
    utils::step(&format!(
        "开始 Java 配置：平台 {} / 包管理器 {} / 版本工具 {} / 镜像 {}",
        crate::platform::current_os(),
        request.plan.manager,
        version_manager.label(),
        mirror.label
    ));

    if !request.plan.skip_system {
        let manager = PackageManager::parse_id(&request.plan.manager)
            .with_context(|| format!("未知的包管理器：{}", request.plan.manager))?;
        crate::platform::install_prerequisites(manager)?;
    } else {
        utils::warn("已跳过系统前置依赖检查");
    }

    match version_manager {
        JavaManager::Direct => {
            install_jdk_direct(request, mirror)?;
            configure_shell(JavaManager::Direct, mirror)?;
        }
        JavaManager::Sdkman => {
            install_sdkman(mirror, method, request.plan.overseas())?;
            install_jdk_with_sdkman(&dist, mirror)?;
        }
        JavaManager::Jabba => {
            install_jabba(mirror, method, request.plan.overseas())?;
            if let Some(bin) = jabba_binary_path()
                && let Some(parent) = bin.parent()
            {
                utils::prepend_path(parent);
            }
            install_jdk_with_jabba(&dist, mirror)?;
        }
    }
    utils::success(&format!(
        "Java 环境配置完成（JDK {dist}），若命令不可用请重新打开终端"
    ));
    Ok(())
}

/// 切换已安装 JDK 版本。
pub fn switch_version(request: &JavaRequest) -> Result<()> {
    let (version_manager, mirror, _, dist) = validate(request)?;
    match version_manager {
        JavaManager::Direct => {
            bail!("直接安装的 Temurin JDK 无法通过版本工具切换，请选择 SDKMAN! 或 Jabba")
        }
        JavaManager::Sdkman => {
            utils::step(&format!("切换 JDK 版本：sdk use java {dist}"));
            let script = format!(
                "export SDKMAN_CANDIDATES_API=\"{}\"; source \"$HOME/.sdkman/bin/sdkman-init.sh\" && sdk use java {dist} && sdk default java {dist} && java -version",
                mirror.sdkman_api
            );
            if cfg!(target_os = "windows") {
                bail!("SDKMAN! 不支持原生 Windows，请在 WSL 中切换版本");
            }
            let bash = crate::bash::sdkman_bash()?;
            utils::run_command(&bash, &["-c", &script])?;
            // SDKMAN 的 java 只在该 shell 会话的 PATH 内，已在脚本末尾验证，不再单独执行。
            return Ok(());
        }
        JavaManager::Jabba => {
            let envs = [("JABBA_INDEX", mirror.jabba_index)];
            utils::step(&format!("切换 JDK 版本：jabba use {dist}"));
            utils::run_command_env("jabba", &["alias", "default", dist.as_str()], &envs)?;
            utils::run_command_env("jabba", &["use", &dist], &envs)?;
        }
    }
    utils::run_command("java", &["-version"])?;
    Ok(())
}

/// 切换下载源：只重写 devkit 管理的配置块，不重新安装。
pub fn switch_source(request: &JavaRequest) -> Result<()> {
    let (version_manager, mirror, _, _) = validate(request)?;
    utils::step(&format!("切换 Java 下载源：{}", mirror.label));
    match version_manager {
        JavaManager::Direct => configure_shell(JavaManager::Direct, mirror)?,
        JavaManager::Sdkman => {
            configure_sdkman_mirror(mirror)?;
            configure_shell(JavaManager::Sdkman, mirror)?;
        }
        JavaManager::Jabba => configure_shell(JavaManager::Jabba, mirror)?,
    }
    utils::success(&format!(
        "已切换到 {}：SDKMAN API={}，JABBA_INDEX={}",
        mirror.label, mirror.sdkman_api, mirror.jabba_index
    ));
    Ok(())
}

pub fn plan(request: &JavaRequest) -> Result<PlanInfo> {
    let (version_manager, mirror, method, dist) = validate(request)?;
    let overseas = request.plan.overseas();
    let mut features = vec![
        format!(
            "工具本体下载：{}",
            if overseas {
                "海外官方直连"
            } else {
                "国内加速代理"
            }
        ),
        format!("下载源：{}", mirror.label),
        format!("SDKMAN 候选索引：{}", mirror.sdkman_api),
        format!("Jabba 远程索引：{}", mirror.jabba_index),
        format!("Temurin 下载镜像：{}", mirror.adoptium),
    ];
    let mut commands = Vec::new();
    let mut warnings = Vec::new();

    match version_manager {
        JavaManager::Direct => {
            let manager = PackageManager::parse_id(&request.plan.manager)
                .map(|item| item.label())
                .unwrap_or("包管理器");
            commands.push(format!(
                "# 通过 {manager} 安装 Temurin JDK {}",
                request.plan.java_version
            ));
            commands.push("java -version".to_string());
            warnings.push(
                "直接安装的 JDK 不支持切版本 / 切源；如需多版本共存请选择 SDKMAN! 或 Jabba。"
                    .to_string(),
            );
        }
        JavaManager::Sdkman => {
            features.push("工具本体：get.sdkman.io 官方脚本安装；候选索引固定官方 API（国内镜像站 /sdkman/ 非 API，会导致所有版本判为不可用）".to_string());
            features.push(format!(
                "SDKMAN 国内镜像兼容项：bucket={}，Temurin 索引={}，下载地址={}",
                mirror.sdkman_bucket_url,
                mirror.sdkman_default_candidate_repo,
                mirror.sdkman_rosetta_url
            ));
            features.push("项目级自动切换：在项目根放 .sdkmanrc（java=<标识>），开启 sdkman_auto_env=true 后进入目录自动 use".to_string());
            if method == InstallMethod::Proxy {
                commands.push(
                    "# 安装脚本：get.sdkman.io 官方地址（下载加速由镜像兼容项与 Temurin/Jabba 镜像完成）".to_string(),
                );
            } else {
                commands.push("# 安装脚本：get.sdkman.io 官方地址直连".to_string());
            }
            commands.push(format!(
                "export SDKMAN_CANDIDATES_API=\"{}\"",
                mirror.sdkman_api
            ));
            commands.push("# ~/.sdkman/etc/config（按所选源幂等写入）".to_string());
            for entry in sdkman_config_entries(mirror) {
                commands.push(render_sdkman_config_line(&entry));
            }
            commands.push(format!("sdk install java {dist}"));
            commands.push(format!("sdk default java {dist}"));
            commands.push(format!(
                "# 项目级：echo \"java={dist}\" > .sdkmanrc && sdk env init"
            ));
            commands.push("# SDKMAN! 需要 Bash 4+：macOS 自带 3.2 不满足，将自动检测并优先使用 Homebrew 的 bash（缺失时 brew install bash）".to_string());
            warnings.push(
                "SDKMAN! 仅支持 macOS / Linux，Windows 请使用 Jabba 或在 WSL 中使用。".to_string(),
            );
            warnings.push("执行时会把短标识（如 21-tem）自动解析为该大版本的最新完整标识（如 21.0.13.1+2-tem）；也可运行 sdk list java 手动指定。".to_string());
            warnings.push("sdkman_bucket_url / sdkman_default_candidate_repo / sdkman_rosetta_url 是兼容项，现代 SDKMAN 5.x 不读取；候选索引固定官方 API，SDKMAN 的 JDK 下载仍由 broker 跳转（可能落到 GitHub）。需要完全走国内包下载时，建议选 Jabba 或直接安装。".to_string());
            warnings.push("切换版本需在新的 shell 中生效。".to_string());
        }
        JavaManager::Jabba => {
            features
                .push("工具本体：官方 install.sh / install.ps1 + gh 多代理加速下载".to_string());
            features.push("项目级自动切换：在项目根放 .jabbarc（内容为 temurin@17 等标识），进入目录执行 jabba use 自动切换".to_string());
            let installer = if cfg!(target_os = "windows") {
                JABBA_INSTALLER_PS
            } else {
                JABBA_INSTALLER
            };
            if overseas {
                commands.push(format!("# 安装脚本：{installer} 海外官方直连"));
            } else if method == InstallMethod::Proxy {
                commands.push(format!(
                    "# 安装脚本：官方地址 + {} 等国内代理依次尝试",
                    GH_PROXIES[0]
                ));
                commands.push(format!("# {installer}"));
            } else {
                commands.push(format!("# 安装脚本：{installer} 官方直连"));
            }
            commands.push(format!("export JABBA_INDEX=\"{}\"", mirror.jabba_index));
            commands.push(format!("jabba install {dist}"));
            commands.push(format!("jabba alias default {dist}"));
            commands.push(format!("# 项目级：echo \"{dist}\" > .jabbarc && jabba use"));
            warnings.push(format!(
                "若索引下载失败，可改用自定义 URL，例如 jabba install {dist}=tgz+{}/… 。",
                mirror.adoptium
            ));
            warnings.push("切换版本需在新的 shell 中生效。".to_string());
        }
    }
    warnings.push("首次访问无任何默认源，严格按你选择的镜像执行；选择会被记住并回填。".to_string());
    if request.dry_run {
        warnings.push("预览模式：只打印命令，不实际修改系统。".to_string());
    }

    Ok(PlanInfo {
        description: format!(
            "安装 Temurin JDK {}，版本工具：{}，下载源：{}",
            request.plan.java_version,
            version_manager.label(),
            mirror.label
        ),
        features,
        commands,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(vm: &str, mirror_id: &str, method: &str) -> JavaRequest {
        JavaRequest {
            plan: JavaPlan {
                manager: if cfg!(target_os = "windows") {
                    "winget"
                } else {
                    "brew"
                }
                .to_string(),
                version_manager: vm.to_string(),
                java_version: 21,
                dist_version: None,
                mirror: Some(mirror_id.to_string()),
                install_method: Some(method.to_string()),
                network: None,
                skip_system: false,
            },
            dry_run: true,
        }
    }

    #[test]
    fn mirror_both_indexes_are_present() {
        for item in MIRRORS {
            assert!(!item.sdkman_api.is_empty());
            assert!(!item.jabba_index.is_empty());
            assert!(!item.adoptium.is_empty());
        }
    }

    #[test]
    fn sdkman_api_always_official() {
        // 国内镜像站的 /sdkman/ 不是 Candidates API，设为 candidates_api 会让所有版本判 invalid。
        for item in MIRRORS {
            assert_eq!(
                item.sdkman_api, SDKMAN_OFFICIAL_API,
                "镜像 {} 的 sdkman_api 必须指向官方 API",
                item.id
            );
        }
    }

    #[test]
    fn sdkman_config_entries_use_selected_mirror_and_official_api() {
        let tuna = mirror("tsinghua").unwrap();
        let entries = sdkman_config_entries(tuna);
        let rendered: Vec<String> = entries.iter().map(render_sdkman_config_line).collect();
        assert!(rendered.iter().any(|line| line
            == "sdkman_bucket_url=https://mirrors.tuna.tsinghua.edu.cn/sdkman"));
        assert!(rendered.iter().any(|line| line
            == "sdkman_default_candidate_repo=https://mirrors.tuna.tsinghua.edu.cn/Adoptium/releases/index.json"));
        assert!(rendered.iter().any(|line| line
            == "sdkman_rosetta_url=https://mirrors.tuna.tsinghua.edu.cn/Adoptium/releases/download"));
        assert!(
            rendered
                .iter()
                .any(|line| line == "sdkman_candidates_api=https://api.sdkman.io/2")
        );
        // 点号键名必须注释，否则 SDKMAN source 配置时 shell 会报错。
        assert!(
            rendered
                .iter()
                .any(|line| line.starts_with("# sdkman.api="))
        );
        assert!(!rendered.iter().any(|line| line.starts_with("sdkman.api=")));
    }

    #[test]
    fn sdkman_plan_shows_mirror_config_lines() {
        let value = request("sdkman", "ustc", "proxy");
        let info = plan(&value).unwrap();
        for key in [
            "sdkman_bucket_url=",
            "# sdkman.api=",
            "sdkman_default_candidate_repo=",
            "sdkman_rosetta_url=",
            "sdkman_curl_max_time=180",
            "sdkman_healthcheck_enable=false",
        ] {
            assert!(
                info.commands.iter().any(|line| line.contains(key)),
                "预览缺少 {key}"
            );
        }
    }

    #[test]
    fn full_identifiers_are_not_reparsed() {
        // 已是完整标识或非 tem 厂商时，解析函数应原样返回（避免误改）。
        assert_eq!(
            resolve_sdkman_identifier("17.0.20.1+1-tem"),
            "17.0.20.1+1-tem"
        );
        assert_eq!(resolve_sdkman_identifier("21.0.5-tem"), "21.0.5-tem");
        assert_eq!(resolve_sdkman_identifier("17-graal"), "17-graal");
    }

    #[test]
    fn missing_mirror_is_rejected() {
        let mut value = request("sdkman", "tsinghua", "proxy");
        value.plan.mirror = None;
        assert!(validate(&value).is_err());
    }

    #[test]
    fn unsupported_java_version_is_rejected() {
        let mut value = request("jabba", "aliyun", "proxy");
        value.plan.java_version = 99;
        assert!(validate(&value).is_err());
    }

    #[test]
    fn non_lts_major_versions_are_accepted() {
        let mut value = request("jabba", "aliyun", "proxy");
        value.plan.java_version = 19;
        assert!(validate(&value).is_ok());
    }

    #[test]
    fn sdkman_is_rejected_on_windows() {
        let value = request("sdkman", "tsinghua", "proxy");
        let result = validate(&value);
        if cfg!(target_os = "windows") {
            assert!(result.is_err());
        } else {
            assert!(result.is_ok());
        }
    }

    #[test]
    fn dist_version_defaults_per_manager() {
        let sdkman = request("sdkman", "tsinghua", "proxy");
        let (vm, _, _, dist) = validate(&sdkman).unwrap();
        assert_eq!(vm, JavaManager::Sdkman);
        assert_eq!(dist, "21-tem");

        let jabba = request("jabba", "tsinghua", "proxy");
        let (vm, _, _, dist) = validate(&jabba).unwrap();
        assert_eq!(vm, JavaManager::Jabba);
        assert_eq!(dist, "temurin@21");
    }

    #[test]
    fn custom_dist_version_overrides_default() {
        let mut value = request("sdkman", "ustc", "proxy");
        value.plan.dist_version = Some("21.0.5-tem".to_string());
        let (_, _, _, dist) = validate(&value).unwrap();
        assert_eq!(dist, "21.0.5-tem");
    }

    #[test]
    fn sdkman_plan_uses_selected_mirror() {
        let value = request("sdkman", "aliyun", "proxy");
        let info = plan(&value).unwrap();
        // SDKMAN 候选索引必须是官方 API；国内镜像站的 /sdkman/ 不是 API。
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("https://api.sdkman.io/2"))
        );
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("sdk install java 21-tem"))
        );
        assert!(info.features.iter().any(|line| line.contains(".sdkmanrc")));
    }

    #[test]
    fn jabba_plan_uses_selected_index_and_project_file() {
        let value = request("jabba", "tsinghua", "proxy");
        let info = plan(&value).unwrap();
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("JABBA_INDEX") && line.contains("gh-proxy.com"))
        );
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("jabba install temurin@21"))
        );
        assert!(info.features.iter().any(|line| line.contains(".jabbarc")));
    }

    #[test]
    fn proxy_urls_domestic_puts_proxies_first() {
        let urls = proxy_urls("https://example.com/file", false);
        assert_eq!(urls.len(), 4);
        assert!(urls[0].starts_with("https://gh-proxy.com/"));
        assert_eq!(urls[3], "https://example.com/file");
    }

    #[test]
    fn proxy_urls_overseas_only_official() {
        let urls = proxy_urls("https://example.com/file", true);
        assert_eq!(urls, vec!["https://example.com/file"]);
    }
}
