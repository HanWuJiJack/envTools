//! Go 版本工具专项流程：可选安装 voidint/g 或 gvm，国内镜像优先，支持切版本与切源。
//!
//! 设计要点：
//! - g 用 `G_MIRROR`（需带采集器前缀）下载 Go 版本，gvm 用 `GO_BINARY_BASE_URL` 覆盖二进制源；
//! - 两个工具本体都用 GitHub 官方地址 + 国内加速代理依次尝试，g 的二进制额外做 SHA256 校验；
//! - devkit 自己管理 shell 配置块（带标记），切源时幂等替换，卸载时可精确清理；
//! - 严格按用户主动选择执行：版本工具、下载源、安装方式都必选，首次访问无默认值。

use crate::manager::PackageManager;
use crate::utils::{self, is_dry_run};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const G_VERSION: &str = "v1.8.0";
const G_RELEASE_BASE: &str = "https://github.com/voidint/g/releases/download/v1.8.0";
const GVM_INSTALLER: &str =
    "https://raw.githubusercontent.com/moovweb/gvm/master/binscripts/gvm-installer";

/// GitHub 加速代理，顺序尝试；首个成功即返回。
/// ghfast.top 自 2025 起返回 403「Forbidden by black list」，降级为末位兜底；
/// gh-proxy.com / ghproxy.net 实测可用，优先尝试，避免每次下载都先撞 403。
const GH_PROXIES: [&str; 3] = [
    "https://gh-proxy.com/",
    "https://ghproxy.net/",
    "https://ghfast.top/",
];

const GOPROXY_CN: &str = "https://goproxy.cn,direct";

/// 一个下载源同时决定：g 的 G_MIRROR、gvm 的 GO_BINARY_BASE_URL、go module 的 GOPROXY。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoMirror {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    /// voidint/g 需要形如 `fancyindex|https://...` 的采集器前缀。
    pub g_mirror: &'static str,
    /// gvm 只需要二进制基础地址，脚本会自行拼 `{base}/{version}.{os}-{arch}.tar.gz`。
    pub binary_base: &'static str,
    pub goproxy: &'static str,
    pub recommended: bool,
}

pub const MIRRORS: [GoMirror; 4] = [
    GoMirror {
        id: "google-cn",
        label: "Go 官方中国镜像",
        description: "golang.google.cn + goproxy.cn，国内访问快，版本与官方同步",
        g_mirror: "official|https://golang.google.cn/dl/",
        binary_base: "https://golang.google.cn/dl",
        goproxy: GOPROXY_CN,
        recommended: true,
    },
    GoMirror {
        id: "aliyun",
        label: "阿里云镜像",
        description: "阿里云 Go 发行版 + 阿里云模块代理，适合国内网络",
        g_mirror: "fancyindex|https://mirrors.aliyun.com/golang/",
        binary_base: "https://mirrors.aliyun.com/golang",
        goproxy: "https://mirrors.aliyun.com/goproxy/,direct",
        recommended: false,
    },
    GoMirror {
        id: "ustc",
        label: "中科大镜像",
        description: "USTC Go 发行版；模块代理自动使用 goproxy.cn（USTC 未提供 goproxy）",
        g_mirror: "autoindex|https://mirrors.ustc.edu.cn/golang/",
        binary_base: "https://mirrors.ustc.edu.cn/golang",
        goproxy: GOPROXY_CN,
        recommended: false,
    },
    GoMirror {
        id: "official",
        label: "Go 官方源（海外）",
        description: "go.dev + proxy.golang.org；适合可直连海外的网络",
        g_mirror: "official|https://go.dev/dl/",
        binary_base: "https://go.dev/dl",
        goproxy: "https://proxy.golang.org,direct",
        recommended: false,
    },
];

pub fn mirror(id: &str) -> Option<GoMirror> {
    MIRRORS.iter().copied().find(|item| item.id == id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GoManager {
    /// 不使用版本工具，直接用包管理器安装官方 Go。
    Direct,
    G,
    Gvm,
}

impl GoManager {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "direct" => Some(Self::Direct),
            "g" => Some(Self::G),
            "gvm" => Some(Self::Gvm),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::G => "g",
            Self::Gvm => "gvm",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Direct => "不安装（仅官方 Go）",
            Self::G => "voidint/g",
            Self::Gvm => "gvm",
        }
    }

    pub fn supported(self) -> bool {
        match self {
            // gvm 的 shell 脚本依赖 Unix 工具链，原生不支持 Windows。
            Self::Gvm => !cfg!(target_os = "windows"),
            _ => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallMethod {
    /// 下载官方预编译二进制并校验 SHA256（快，推荐）。
    Binary,
    /// 下载官方 install.sh 执行（脚本内再下载二进制）。
    Script,
}

impl InstallMethod {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "binary" => Some(Self::Binary),
            "script" => Some(Self::Script),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Binary => "binary",
            Self::Script => "script",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GoPlan {
    pub manager: String,
    pub version_manager: String,
    pub go_version: String,
    /// 用户主动选择的下载源 id，无默认。
    pub mirror: Option<String>,
    /// g 的安装方式：binary / script；gvm 固定脚本安装。
    #[serde(default)]
    pub install_method: Option<String>,
    /// 顶部网络环境：overseas 走官方直连，其余（国内/缺省）走 gh 加速代理。
    #[serde(default)]
    pub network: Option<String>,
    #[serde(default)]
    pub skip_system: bool,
}

impl GoPlan {
    fn overseas(&self) -> bool {
        utils::is_overseas(self.network.as_deref())
    }
}

impl GoPlan {
    fn version_manager(&self) -> Result<GoManager> {
        GoManager::parse(&self.version_manager)
            .ok_or_else(|| anyhow::anyhow!("未知的版本工具：{}", self.version_manager))
    }

    fn mirror(&self) -> Result<GoMirror> {
        let id = self
            .mirror
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("请先主动选择 Go 下载源"))?;
        mirror(id).ok_or_else(|| anyhow::anyhow!("未知的 Go 下载源：{id}"))
    }

    fn install_method(&self) -> Result<InstallMethod> {
        let id = self.install_method.as_deref().unwrap_or("binary");
        InstallMethod::parse(id).ok_or_else(|| anyhow::anyhow!("未知的 g 安装方式：{id}"))
    }
}

#[derive(Deserialize)]
pub struct GoRequest {
    #[serde(flatten)]
    pub plan: GoPlan,
    #[serde(default)]
    pub dry_run: bool,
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
    pub goproxy: &'static str,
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
    pub direct_go_installed: bool,
    pub g_installed: bool,
    pub gvm_installed: bool,
    pub current_go: String,
    pub current_goproxy: String,
}

pub fn g_binary_path() -> Option<PathBuf> {
    utils::home_dir().ok().map(|home| {
        #[cfg(target_os = "windows")]
        {
            home.join(".g").join("bin").join("g.exe")
        }
        #[cfg(not(target_os = "windows"))]
        {
            home.join(".g").join("bin").join("g")
        }
    })
}

pub fn gvm_script_path() -> Option<PathBuf> {
    utils::home_dir()
        .ok()
        .map(|home| home.join(".gvm").join("scripts").join("gvm"))
}

/// g / gvm 安装的 go 不在 devkit 进程的 PATH 中（shell 配置未 source），
/// 运行 go 命令时要显式前置对应 bin 目录。
fn go_bin_dir(manager: GoManager, version: &str) -> Option<PathBuf> {
    let home = utils::home_dir().ok()?;
    match manager {
        GoManager::Direct => None,
        GoManager::G => Some(home.join(".g").join("go").join("bin")),
        GoManager::Gvm => Some(
            home.join(".gvm")
                .join("gos")
                .join(format!("go{}", version.trim_start_matches("go")))
                .join("bin"),
        ),
    }
}

/// 验证 go 可用；版本管理器安装的 go 不在进程 PATH 中，用绝对路径调用，
/// 同时给子进程补 PATH（go 内部还会调用 go tool）。
fn verify_go(manager: GoManager, version: &str) -> Result<()> {
    match go_bin_dir(manager, version) {
        Some(dir) => {
            let go = dir.join(go_exe_name());
            if !go.is_file() {
                bail!("找不到 Go 可执行文件：{}", go.display());
            }
            let path = utils::path_with_prefix(&dir);
            utils::run_command_env(&go.to_string_lossy(), &["version"], &[("PATH", &path)])
        }
        None => utils::run_command("go", &["version"]),
    }
}

fn go_exe_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "go.exe"
    } else {
        "go"
    }
}

/// 状态接口用：依次从系统 PATH、g、gvm 中定位 go 可执行文件。
fn detect_go_binary() -> Option<PathBuf> {
    if utils::command_exists("go") {
        return Some(PathBuf::from("go"));
    }
    let home = utils::home_dir().ok()?;
    let g_bin = home.join(".g").join("go").join("bin").join(go_exe_name());
    if g_bin.is_file() {
        return Some(g_bin);
    }
    let mut candidates: Vec<PathBuf> = fs::read_dir(home.join(".gvm").join("gos"))
        .ok()?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("go"))
        })
        .map(|path| path.join("bin").join(go_exe_name()))
        .filter(|path| path.is_file())
        .collect();
    candidates.sort_by(|a, b| b.cmp(a));
    candidates.into_iter().next()
}

fn run_go_output(args: &[&str]) -> Option<String> {
    let program = detect_go_binary()?;
    let output = Command::new(program).args(args).output().ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        None
    }
}

fn g_installed() -> bool {
    utils::command_exists("g") || g_binary_path().is_some_and(|path| path.is_file())
}

/// g 装在 ~/.g/bin，服务重启后该目录不一定在进程 PATH 中；
/// 优先用 PATH 里的 g，否则回退到已知安装路径，避免"检测到已安装却执行不到"。
fn g_command() -> String {
    if utils::command_exists("g") {
        return "g".to_string();
    }
    g_binary_path()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| "g".to_string())
}

/// 判断已安装版本目录是否匹配用户所选版本。
///
/// 用户可能选大版本（如 `1.27`），而目录是精确版本（`1.27.5`）。
/// 精确匹配优先；否则按 `1.27.` 前缀匹配，避免把 `1.2` 误判成 `1.27`。
fn version_dir_matches(dir_name: &str, version: &str) -> bool {
    if dir_name == version {
        return true;
    }
    dir_name.starts_with(&format!("{version}."))
}

/// 在目录下查找匹配版本的子目录，返回找到的精确版本名（可能为空）。
fn find_installed_version(
    root: std::path::PathBuf,
    version: &str,
    strip_go: bool,
) -> Option<String> {
    if root.join(version).is_dir() {
        return Some(version.to_string());
    }
    let entries = std::fs::read_dir(&root).ok()?;
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let candidate = if strip_go {
            name.strip_prefix("go").unwrap_or(&name)
        } else {
            &name
        };
        if version_dir_matches(candidate, version) {
            return Some(candidate.to_string());
        }
    }
    None
}

fn gvm_installed() -> bool {
    gvm_script_path().is_some_and(|path| path.is_file())
}

fn current_go_version() -> String {
    match run_go_output(&["version"]) {
        Some(text) => text
            .split_whitespace()
            .nth(2)
            .unwrap_or(text.as_str())
            .trim_start_matches("go")
            .to_string(),
        None => String::new(),
    }
}

fn current_goproxy() -> String {
    run_go_output(&["env", "GOPROXY"]).unwrap_or_default()
}

pub fn status_info() -> StatusInfo {
    let g_on = g_installed();
    let gvm_on = gvm_installed();
    StatusInfo {
        managers: vec![
            ManagerOption {
                id: GoManager::Direct.id(),
                label: GoManager::Direct.label(),
                description: "直接用所选包管理器安装官方 Go，不引入版本工具",
                installed: utils::command_exists("go"),
                supported: true,
                recommended: false,
            },
            ManagerOption {
                id: GoManager::G.id(),
                label: GoManager::G.label(),
                description: "轻量、跨平台，命令简单；用 G_MIRROR 走国内镜像，支持多个版本切换",
                installed: g_on,
                supported: true,
                recommended: true,
            },
            ManagerOption {
                id: GoManager::Gvm.id(),
                label: GoManager::Gvm.label(),
                description: "老牌 Unix 工具，独有 pkgset 可隔离项目 GOPATH；Windows 不支持",
                installed: gvm_on,
                supported: GoManager::Gvm.supported(),
                recommended: false,
            },
        ],
        mirrors: MIRRORS
            .iter()
            .map(|item| MirrorOption {
                id: item.id,
                label: item.label,
                description: item.description,
                goproxy: item.goproxy,
                recommended: item.recommended,
            })
            .collect(),
        install_methods: vec![
            MethodOption {
                id: InstallMethod::Binary.id(),
                label: "预编译二进制",
                description: "国内代理下载官方 release 压缩包，校验 SHA256 后安装，最快",
                recommended: false,
            },
            MethodOption {
                id: InstallMethod::Script.id(),
                label: "官方安装脚本（推荐）",
                description: "国内代理下载 install.sh；脚本内部再从 GitHub 拉取二进制，默认使用官方脚本安装",
                recommended: true,
            },
        ],
        direct_go_installed: utils::command_exists("go"),
        g_installed: g_on,
        gvm_installed: gvm_on,
        current_go: current_go_version(),
        current_goproxy: current_goproxy(),
    }
}

fn normalize_version(input: &str) -> Result<String> {
    let value = input.trim().trim_start_matches("go");
    let parts: Vec<&str> = value.split('.').collect();
    if parts.is_empty()
        || parts.len() > 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
    {
        bail!("Go 版本格式无效：{input}，示例：1.24.0 或 1.24");
    }
    Ok(parts.join("."))
}

/// 校验请求并返回解析后的版本工具、下载源与规范化版本。
pub fn validate(request: &GoRequest) -> Result<(GoManager, GoMirror, String)> {
    let manager = PackageManager::parse_id(&request.plan.manager)
        .with_context(|| format!("未知的包管理器：{}", request.plan.manager))?;
    let valid = (manager.is_macos() && cfg!(target_os = "macos"))
        || (manager.is_windows() && cfg!(target_os = "windows"));
    if !valid {
        bail!("包管理器 {} 不适用于当前系统", manager.label());
    }

    let version_manager = request.plan.version_manager()?;
    if !version_manager.supported() {
        bail!(
            "版本工具 {} 不支持当前系统，请选择其他工具",
            version_manager.label()
        );
    }
    let mirror = request.plan.mirror()?;
    let version = normalize_version(&request.plan.go_version)?;
    if version_manager == GoManager::G {
        let _ = request.plan.install_method()?;
    }
    Ok((version_manager, mirror, version))
}

fn g_asset() -> Result<(&'static str, &'static str)> {
    let (os, ext) = if cfg!(target_os = "windows") {
        ("windows", "zip")
    } else {
        ("darwin", "tar.gz")
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => bail!("voidint/g 暂不支持当前架构：{other}"),
    };
    let name: &'static str = match (os, arch, ext) {
        ("windows", "amd64", "zip") => "g1.8.0.windows-amd64.zip",
        ("windows", "arm64", "zip") => "g1.8.0.windows-arm64.zip",
        ("darwin", "amd64", "tar.gz") => "g1.8.0.darwin-amd64.tar.gz",
        ("darwin", "arm64", "tar.gz") => "g1.8.0.darwin-arm64.tar.gz",
        _ => bail!("voidint/g 暂无适配当前平台的预编译包"),
    };
    Ok((name, ext))
}

/// 工具本体脚本/仓库的下载地址：海外只给官方直连；国内代理优先、官方兜底。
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

fn validate_sha256(file: &Path, checksums: &Path, asset: &str) -> Result<()> {
    if is_dry_run() {
        utils::info(&format!(
            "[dry-run] 将校验 {asset} 的 SHA256（与 sha256sum.txt 比对）"
        ));
        return Ok(());
    }
    let content = fs::read_to_string(checksums).with_context(|| "无法读取 SHA256 校验文件")?;
    let expected = content
        .lines()
        .find(|line| line.trim_end().ends_with(asset))
        .and_then(|line| line.split_whitespace().next())
        .map(|value| value.to_ascii_lowercase())
        .with_context(|| format!("校验文件中找不到 {asset} 的 SHA256"))?;

    let args: Vec<&str> = if cfg!(target_os = "windows") {
        vec![
            "-NoProfile",
            "-Command",
            "(Get-FileHash -Algorithm SHA256 -LiteralPath 'PATH').Hash.ToLower()",
        ]
    } else {
        vec!["-a", "256", "PATH"]
    };
    let program = if cfg!(target_os = "windows") {
        "powershell"
    } else {
        "shasum"
    };
    let path = file.to_string_lossy().to_string();
    let args: Vec<String> = args
        .into_iter()
        .map(|part| {
            if part == "PATH" {
                path.clone()
            } else {
                part.to_string()
            }
        })
        .collect();
    let output = Command::new(program)
        .args(&args)
        .output()
        .with_context(|| format!("无法执行 {program} 计算 SHA256"))?;
    if !output.status.success() {
        bail!(
            "计算 SHA256 失败：{}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let actual = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if actual != expected {
        bail!("SHA256 校验失败：期望 {expected}，实际 {actual}");
    }
    utils::success(&format!("SHA256 校验通过（{asset}）"));
    Ok(())
}

fn install_g_binary(overseas: bool) -> Result<()> {
    let (asset, ext) = g_asset()?;
    let url = format!("{G_RELEASE_BASE}/{asset}");
    let archive = utils::temp_path(&format!("g-{asset}"));
    let checksum_file = utils::temp_path("g-sha256sum.txt");
    let used = utils::download_file_with_fallback(&proxy_urls(&url, overseas), &archive)?;
    utils::info(&format!("voidint/g 二进制下载通道：{used}"));

    let checksum_url = format!("{G_RELEASE_BASE}/sha256sum.txt");
    let used =
        utils::download_file_with_fallback(&proxy_urls(&checksum_url, overseas), &checksum_file)?;
    utils::info(&format!("SHA256 清单下载通道：{used}"));
    validate_sha256(&archive, &checksum_file, asset)?;

    if is_dry_run() {
        let home = utils::home_dir()?;
        utils::info(&format!(
            "[dry-run] 将解压 {asset} 并安装到 {}",
            home.join(".g").join("bin").display()
        ));
        return Ok(());
    }

    let home = utils::home_dir()?;
    let bin_dir = home.join(".g").join("bin");
    fs::create_dir_all(&bin_dir).with_context(|| "无法创建 ~/.g/bin")?;

    let unpack = utils::temp_path("g-unpack");
    if unpack.exists() {
        fs::remove_dir_all(&unpack)?;
    }
    fs::create_dir_all(&unpack)?;

    if ext == "zip" {
        let archive_str = archive.to_string_lossy().to_string();
        let unpack_str = unpack.to_string_lossy().to_string();
        let script = format!(
            "Expand-Archive -LiteralPath '{archive_str}' -DestinationPath '{unpack_str}' -Force"
        );
        utils::run_command("powershell", &["-NoProfile", "-Command", &script])?;
    } else {
        utils::run_command(
            "tar",
            &[
                "-xzf",
                &archive.to_string_lossy(),
                "-C",
                &unpack.to_string_lossy(),
            ],
        )?;
    }
    let binary_name = if cfg!(target_os = "windows") {
        "g.exe"
    } else {
        "g"
    };
    let source =
        find_file(&unpack, binary_name).with_context(|| format!("解压后找不到 {binary_name}"))?;
    let target = bin_dir.join(binary_name);
    fs::copy(&source, &target).with_context(|| format!("无法安装 {binary_name}"))?;
    #[cfg(not(target_os = "windows"))]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
    }
    utils::prepend_path(&bin_dir);
    utils::success(&format!(
        "voidint/g {G_VERSION} 已安装到 {}",
        target.display()
    ));
    Ok(())
}

fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_file(&path, name) {
                return Some(found);
            }
        } else if path.file_name().and_then(|value| value.to_str()) == Some(name) {
            return Some(path);
        }
    }
    None
}

fn install_g_script(overseas: bool) -> Result<()> {
    let script = utils::temp_path("g-install.sh");
    let used = utils::download_file_with_fallback(
        &proxy_urls(
            "https://raw.githubusercontent.com/voidint/g/master/install.sh",
            overseas,
        ),
        &script,
    )?;
    utils::info(&format!("voidint/g 安装脚本下载通道：{used}"));
    let script_path = script.to_string_lossy().to_string();
    utils::run_command("/bin/bash", &[script_path.as_str()])?;
    Ok(())
}

fn install_g(mirror: GoMirror, method: InstallMethod, overseas: bool) -> Result<()> {
    if g_installed() {
        utils::info("voidint/g 已安装，跳过工具安装");
    } else {
        utils::step(&format!(
            "安装 voidint/g（方式：{}，网络：{}）",
            match method {
                InstallMethod::Binary => "预编译二进制 + SHA256 校验",
                InstallMethod::Script => "官方安装脚本",
            },
            if overseas {
                "海外官方直连"
            } else {
                "国内加速代理"
            }
        ));
        match method {
            InstallMethod::Binary => install_g_binary(overseas)?,
            InstallMethod::Script => install_g_script(overseas)?,
        }
    }
    // 无论哪种安装方式，env 文件都由 devkit 按用户所选源重写，确保国内镜像真正生效。
    write_g_env(mirror)?;
    configure_shell(GoManager::G, mirror)?;
    Ok(())
}

fn g_env_lines(mirror: GoMirror) -> Vec<String> {
    #[cfg(target_os = "windows")]
    {
        vec![
            "# g shell setup (devkit)".to_string(),
            "$env:GOROOT=\"$HOME\\.g\\go\"".to_string(),
            "$env:GOPATH=\"$HOME\\go\"".to_string(),
            format!("$env:G_MIRROR=\"{}\"", mirror.g_mirror),
            format!("$env:GOPROXY=\"{}\"", mirror.goproxy),
            "$env:Path=\"$HOME\\.g\\bin;$env:GOROOT\\bin;$env:GOPATH\\bin;$env:Path\"".to_string(),
        ]
    }
    #[cfg(not(target_os = "windows"))]
    {
        vec![
            "# g shell setup (devkit)".to_string(),
            "export GOROOT=\"$HOME/.g/go\"".to_string(),
            "[ -z \"$GOPATH\" ] && export GOPATH=\"$HOME/go\"".to_string(),
            format!("export G_MIRROR=\"{}\"", mirror.g_mirror),
            format!("export GOPROXY=\"{}\"", mirror.goproxy),
            "export PATH=\"$HOME/.g/bin:$GOROOT/bin:$GOPATH/bin:$PATH\"".to_string(),
        ]
    }
}

fn write_g_env(mirror: GoMirror) -> Result<()> {
    let home = utils::home_dir()?;
    let dir = home.join(".g");
    let env_file = dir.join("env");
    let lines = g_env_lines(mirror);
    let content = format!("{}\n", lines.join("\n"));

    if is_dry_run() {
        utils::info(&format!("[dry-run] 将写入 {}：", env_file.display()));
        for line in &lines {
            utils::info(&format!("    {line}"));
        }
        return Ok(());
    }
    fs::create_dir_all(&dir)?;
    fs::write(&env_file, content).with_context(|| "无法写入 ~/.g/env")?;
    utils::success(&format!("已写入 {}", env_file.display()));
    Ok(())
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
fn block_marker(manager: GoManager) -> (&'static str, &'static str) {
    match manager {
        GoManager::Direct => ("# >>> devkit go env >>>", "# <<< devkit go env <<<"),
        GoManager::G => ("# >>> devkit go g >>>", "# <<< devkit go g <<<"),
        GoManager::Gvm => ("# >>> devkit go gvm >>>", "# <<< devkit go gvm <<<"),
    }
}

fn shell_block(manager: GoManager, mirror: GoMirror) -> Vec<String> {
    let (start, end) = block_marker(manager);
    let mut lines = vec![start.to_string()];
    match manager {
        GoManager::Direct => {
            #[cfg(not(target_os = "windows"))]
            lines.push(format!("export GOPROXY=\"{}\"", mirror.goproxy));
            #[cfg(target_os = "windows")]
            lines.push(format!("$env:GOPROXY=\"{}\"", mirror.goproxy));
        }
        GoManager::G => {
            #[cfg(not(target_os = "windows"))]
            {
                lines.push("if [[ -n $(alias g 2>/dev/null) ]]; then unalias g; fi".to_string());
                lines.push("[ -s \"$HOME/.g/env\" ] && \\. \"$HOME/.g/env\"".to_string());
            }
            #[cfg(target_os = "windows")]
            {
                lines.push("$env:GOROOT=\"$HOME\\.g\\go\"".to_string());
                lines.push("$env:GOPATH=\"$HOME\\go\"".to_string());
                lines.push(format!("$env:G_MIRROR=\"{}\"", mirror.g_mirror));
                lines.push(format!("$env:GOPROXY=\"{}\"", mirror.goproxy));
                lines.push(
                    "$env:Path=\"$HOME\\.g\\bin;$env:GOROOT\\bin;$env:GOPATH\\bin;$env:Path\""
                        .to_string(),
                );
            }
        }
        GoManager::Gvm => {
            #[cfg(not(target_os = "windows"))]
            {
                lines.push(format!(
                    "export GO_BINARY_BASE_URL=\"{}\"",
                    mirror.binary_base
                ));
                lines.push(format!("export GOPROXY=\"{}\"", mirror.goproxy));
                lines.push(
                    "[[ -s \"$HOME/.gvm/scripts/gvm\" ]] && source \"$HOME/.gvm/scripts/gvm\""
                        .to_string(),
                );
            }
        }
    }
    lines.push(end.to_string());
    lines
}

/// 把 devkit 管理的 shell 块写入配置；只替换对应工具的块，不动用户其它配置。
fn configure_shell(manager: GoManager, mirror: GoMirror) -> Result<()> {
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

/// 根据网络环境给出 gvm 仓库地址。
/// 海外：官方 GitHub 直连；国内：gh 代理优先、官方兜底（逐个 `ls-remote` 探测可用性）。
/// 原 `ghfast.top/golang/gvm.git` 会被 403 拒绝：代理必须拼完整 GitHub 路径，owner 也是 moovweb 而非 golang。
pub(crate) fn gvm_repo_url(overseas: bool) -> String {
    let official = "https://github.com/moovweb/gvm.git".to_string();
    if overseas {
        return official;
    }
    let mut candidates: Vec<String> = GH_PROXIES
        .iter()
        .map(|prefix| format!("{}https://github.com/moovweb/gvm.git", prefix))
        .collect();
    candidates.push(official);
    for url in &candidates {
        let ok = Command::new("git")
            .args(["ls-remote", "--exit-code", url, "HEAD"])
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if ok {
            utils::info(&format!("gvm 仓库下载地址：{url}"));
            return url.clone();
        }
    }
    utils::info(&format!("gvm 仓库探测均失败，改用：{}", candidates[0]));
    candidates[0].clone()
}

fn install_gvm(overseas: bool) -> Result<()> {
    if gvm_installed() {
        utils::info("gvm 已安装，跳过工具安装");
        return Ok(());
    }
    if cfg!(target_os = "windows") {
        bail!("gvm 原生不支持 Windows，请选择 voidint/g");
    }
    utils::step(&format!(
        "安装 gvm（{}下载官方安装脚本）",
        if overseas {
            "海外官方直连"
        } else {
            "国内加速代理"
        }
    ));
    let script = utils::temp_path("gvm-installer");
    let used = utils::download_file_with_fallback(&proxy_urls(GVM_INSTALLER, overseas), &script)?;
    utils::info(&format!("gvm 安装脚本下载通道：{used}"));
    let script_path = script.to_string_lossy().to_string();
    // GVM_NO_UPDATE_PROFILE 阻止脚本自行往 shell 配置追加无标记行，由 devkit 统一管理。
    let repo = gvm_repo_url(overseas);
    let envs = [("GVM_NO_UPDATE_PROFILE", "1"), ("SRC_REPO", repo.as_str())];
    let command = format!("/bin/bash '{script_path}'");
    if is_dry_run() {
        utils::info(&format!("[dry-run] {command}"));
        return Ok(());
    }
    utils::run_command_env("/bin/bash", &[script_path.as_str()], &envs)?;
    Ok(())
}

fn install_go_with_g(version: &str, mirror: GoMirror) -> Result<()> {
    utils::step(&format!("安装 Go {version}（g，镜像 {}）", mirror.label));
    utils::info(&format!("G_MIRROR={}", mirror.g_mirror));
    let envs = [("G_MIRROR", mirror.g_mirror), ("GOPROXY", mirror.goproxy)];
    let g = g_command();
    let root = utils::home_dir()
        .map(|home| home.join(".g").join("versions"))
        .unwrap_or_default();
    if let Some(exact) = find_installed_version(root, version, false) {
        utils::info(&format!(
            "Go {version} 已安装（{}），跳过下载",
            if exact == version {
                version.to_string()
            } else {
                format!("匹配到 {exact}")
            }
        ));
    } else {
        utils::run_command_env(&g, &["install", version], &envs)?;
    }
    // g use 支持大版本（会切到该版本线最新），无需换成精确版本。
    utils::run_command_env(&g, &["use", version], &envs)?;
    verify_go(GoManager::G, version)?;
    Ok(())
}

/// 从 Go 官方 dl JSON 中找出某个 major.minor 系列的最新完整补丁版本。
/// 接口按发布时间倒序，因此第一个匹配项就是该系列最新稳定版。
fn latest_patch_version(json: &str, version: &str) -> Option<String> {
    let releases: Vec<serde_json::Value> = serde_json::from_str(json).ok()?;
    let prefix = format!("go{version}.");
    releases
        .iter()
        .filter_map(|entry| entry.get("version").and_then(|v| v.as_str()))
        .find(|value| value.starts_with(&prefix))
        .map(|value| value.trim_start_matches("go").to_string())
}

/// 把大版本号（如 1.24）解析为该系列最新完整补丁版本（如 1.24.13）。
/// gvm -B 拼出的下载文件名是 go{version}.{os}-{arch}.tar.gz，官方镜像只有带补丁号的
/// 完整版本（go1.24.13.darwin-amd64.tar.gz），大版本 go1.24 会 404。
///
/// 关键点：必须用 `include=all`，否则官方 JSON 只返回最近几个版本，旧系列（如 1.24）
/// 根本不在列表里，解析会静默失败并回退到 go1.24，最终仍是 404。
/// 查询失败时保留原值，不阻断安装流程。
fn resolve_gvm_version(version: &str) -> String {
    // 仅处理 major.minor 两段的大版本；三段完整版本 / 其它格式原样返回。
    let parts: Vec<&str> = version.split('.').collect();
    if parts.len() != 2
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return version.to_string();
    }
    // 优先国内可直连的 golang.google.cn；include=all 覆盖已归档的旧版本系列。
    let urls = [
        "https://golang.google.cn/dl/?mode=json&include=all",
        "https://go.dev/dl/?mode=json&include=all",
        "https://golang.google.cn/dl/?mode=json",
        "https://go.dev/dl/?mode=json",
    ];
    for url in urls {
        let output = std::process::Command::new("curl")
            .args([
                "-fsSL",
                "--compressed",
                "--connect-timeout",
                "5",
                "--max-time",
                "20",
                url,
            ])
            .output();
        if let Ok(output) = output {
            if !output.status.success() {
                continue;
            }
            let text = String::from_utf8_lossy(&output.stdout);
            if let Some(resolved) = latest_patch_version(&text, version) {
                utils::info(&format!("已将大版本 {version} 解析为完整版本 {resolved}"));
                return resolved;
            }
        }
    }
    version.to_string()
}

fn install_go_with_gvm(version: &str, mirror: GoMirror) -> Result<()> {
    utils::step(&format!(
        "安装 Go {version}（gvm -B 二进制，镜像 {}）",
        mirror.label
    ));
    let resolved = resolve_gvm_version(version);
    let root = utils::home_dir()
        .map(|home| home.join(".gvm").join("gos"))
        .unwrap_or_default();
    let exact = find_installed_version(root.clone(), version, true).or_else(|| {
        // 解析后的完整版本也可能已安装（如上次装到一半），一并识别避免重复下载。
        find_installed_version(root, &resolved, true)
    });
    let tag = format!("go{}", exact.as_deref().unwrap_or(&resolved));
    let install_step = if exact.is_some() {
        utils::info(&format!("Go {version} 已安装（{}），跳过下载", tag));
        String::new()
    } else {
        format!("gvm install {tag} -B && ")
    };
    let script = format!(
        "export GO_BINARY_BASE_URL=\"{}\"; export GOPROXY=\"{}\"; source \"$HOME/.gvm/scripts/gvm\" && {install_step}gvm use {} --default",
        mirror.binary_base, mirror.goproxy, tag
    );
    utils::run_command("/bin/bash", &["-c", &script])?;
    verify_go(GoManager::Gvm, exact.as_deref().unwrap_or(&resolved))?;
    Ok(())
}

/// 一键安装并配置。
fn package_manager(request: &GoRequest) -> Result<PackageManager> {
    PackageManager::parse_id(&request.plan.manager)
        .with_context(|| format!("未知的包管理器：{}", request.plan.manager))
}

pub fn setup(request: &GoRequest) -> Result<()> {
    let (version_manager, mirror, version) = validate(request)?;
    let manager = package_manager(request)?;
    utils::step(&format!(
        "开始 Go 配置：平台 {} / 包管理器 {} / 版本工具 {} / 镜像 {}",
        crate::platform::current_os(),
        manager.label(),
        version_manager.label(),
        mirror.label
    ));

    if !request.plan.skip_system {
        crate::platform::install_prerequisites(manager)?;
    } else {
        utils::warn("已跳过系统前置依赖检查");
    }

    let overseas = request.plan.overseas();
    match version_manager {
        GoManager::Direct => {
            utils::step(&format!("通过 {} 安装官方 Go", manager.label()));
            crate::platform::install_tool(manager, crate::tools::Tool::Go)?;
            configure_shell(GoManager::Direct, mirror)?;
        }
        GoManager::G => {
            let method = request.plan.install_method()?;
            install_g(mirror, method, overseas)?;
            install_go_with_g(&version, mirror)?;
        }
        GoManager::Gvm => {
            install_gvm(overseas)?;
            configure_shell(GoManager::Gvm, mirror)?;
            install_go_with_gvm(&version, mirror)?;
        }
    }
    utils::success(&format!(
        "Go 环境配置完成（Go {version}），若命令不可用请重新打开终端"
    ));
    Ok(())
}

/// 切换已安装 Go 版本。
pub fn switch_version(request: &GoRequest) -> Result<()> {
    let (version_manager, _, version) = validate(request)?;
    // gvm 安装的目录名是完整补丁版本（go1.24.13），用户可能仍按大版本（1.24）切换，
    // 这里复用安装时的解析逻辑，确保 use 和后续验证都指向真实目录。
    let effective_version = match version_manager {
        GoManager::Direct => bail!("直接安装的官方 Go 无法通过版本工具切换，请使用 g 或 gvm"),
        GoManager::G => {
            utils::step(&format!("切换 Go 版本：g use {version}"));
            utils::run_command(&g_command(), &["use", &version])?;
            version
        }
        GoManager::Gvm => {
            let resolved = resolve_gvm_version(&version);
            let root = utils::home_dir()
                .map(|home| home.join(".gvm").join("gos"))
                .unwrap_or_default();
            let exact = find_installed_version(root.clone(), &version, true)
                .or_else(|| find_installed_version(root, &resolved, true));
            let effective = exact.unwrap_or(resolved);
            let tag = format!("go{effective}");
            utils::step(&format!("切换 Go 版本：gvm use {tag} --default"));
            let script = format!("source \"$HOME/.gvm/scripts/gvm\" && gvm use {tag} --default");
            utils::run_command("/bin/bash", &["-c", &script])?;
            effective
        }
    };
    verify_go(version_manager, &effective_version)?;
    Ok(())
}

/// 切换下载源：只重写 devkit 管理的 shell 块，不重新安装。
pub fn switch_source(request: &GoRequest) -> Result<()> {
    let (version_manager, mirror, _) = validate(request)?;
    utils::step(&format!("切换 Go 下载源：{}", mirror.label));
    match version_manager {
        GoManager::Direct => configure_shell(GoManager::Direct, mirror)?,
        GoManager::G => {
            write_g_env(mirror)?;
            configure_shell(GoManager::G, mirror)?;
        }
        GoManager::Gvm => configure_shell(GoManager::Gvm, mirror)?,
    }
    utils::success(&format!(
        "已切换到 {}：GOPROXY={}",
        mirror.label, mirror.goproxy
    ));
    Ok(())
}

pub fn plan(request: &GoRequest) -> Result<PlanInfo> {
    let (version_manager, mirror, version) = validate(request)?;
    let overseas = request.plan.overseas();
    let net_label = if overseas {
        "海外官方直连"
    } else {
        "国内加速代理"
    };
    let mut features = vec![
        format!("工具本体下载：{net_label}"),
        format!("下载源：{}", mirror.label),
        format!("Go 发行版镜像：{}", mirror.binary_base),
        format!("Go 模块代理：{}", mirror.goproxy),
    ];
    let mut commands = Vec::new();
    let mut warnings = Vec::new();

    match version_manager {
        GoManager::Direct => {
            commands.push(format!(
                "# 通过 {} 安装官方 Go（不安装版本工具）",
                PackageManager::parse_id(&request.plan.manager)
                    .map(|item| item.label())
                    .unwrap_or("包管理器")
            ));
            commands.push(format!("# 写入 GOPROXY={}", mirror.goproxy));
        }
        GoManager::G => {
            let method = request.plan.install_method()?;
            match method {
                InstallMethod::Binary => {
                    features.push(format!("g 本体：{net_label}下载预编译包 + SHA256 校验"));
                    commands.push(format!(
                        "# g 二进制：{}",
                        if overseas {
                            "官方 GitHub 直连"
                        } else {
                            "官方地址 + gh-proxy.com/ghproxy.net/ghfast.top 依次尝试"
                        }
                    ));
                    commands.push(format!(
                        "# {G_RELEASE_BASE}/{}（按芯片架构选择）",
                        g_asset()?.0
                    ));
                    commands.push("# 下载 sha256sum.txt 并校验后安装到 ~/.g/bin".to_string());
                }
                InstallMethod::Script => {
                    features.push(format!("g 本体：{net_label}下载官方 install.sh"));
                    commands.push(format!(
                        "# install.sh：{}",
                        if overseas {
                            "官方地址直连"
                        } else {
                            "官方地址 + 三个国内加速代理依次尝试"
                        }
                    ));
                    commands.push(format!(
                        "# curl -fsSL {}raw.githubusercontent.com/voidint/g/master/install.sh | bash",
                        if overseas { "" } else { GH_PROXIES[0] }
                    ));
                }
            }
            commands.push(format!("export G_MIRROR=\"{}\"", mirror.g_mirror));
            commands.push(format!("export GOPROXY=\"{}\"", mirror.goproxy));
            commands.push(format!("g install {version}"));
            commands.push(format!("g use {version}"));
            warnings.push("g 的命令是 g；若与 git 别名冲突，配置块会自动 unalias g。".to_string());
        }
        GoManager::Gvm => {
            features.push(format!(
                "gvm 本体：{net_label}下载官方安装脚本，GVM_NO_UPDATE_PROFILE=1 避免写无标记配置"
            ));
            features.push(
                "gvm 用 -B 直接装二进制，避免源码编译与 bison/mercurial/bootstrap 依赖".to_string(),
            );
            features.push("gvm 独有 pkgset：可为不同项目创建隔离的 GOPATH".to_string());
            commands.push(format!(
                "# curl -fsSL {}{GVM_INSTALLER} | bash",
                if overseas { "" } else { GH_PROXIES[0] }
            ));
            commands.push(format!(
                "# gvm 仓库：{}",
                if overseas {
                    "https://github.com/moovweb/gvm.git（官方直连）"
                } else {
                    "gh 加速代理优先，官方兜底"
                }
            ));
            commands.push(format!(
                "export GO_BINARY_BASE_URL=\"{}\"",
                mirror.binary_base
            ));
            commands.push(format!("export GOPROXY=\"{}\"", mirror.goproxy));
            // 大版本（如 1.24）在执行时会自动解析为该系列最新完整补丁版本（如 1.24.13），
            // 因为 gvm -B 拼出的 go1.24.darwin-amd64.tar.gz 在官方镜像上是 404。
            // 解析走 include=all 的完整版本列表，旧系列也能覆盖；预览保持快速不联网。
            if version.split('.').count() == 2 {
                commands.push(format!(
                    "# 大版本 {version} 会在执行时从完整版本列表解析为最新补丁（如 1.24.13）"
                ));
            }
            commands.push(format!("gvm install go{version} -B"));
            commands.push(format!("gvm use go{version} --default"));
            warnings
                .push("gvm 仅支持 macOS / Linux；切换 Go 版本需在新的 shell 中生效。".to_string());
        }
    }
    warnings.push("首次访问无任何默认源，严格按你选择的镜像执行；选择会被记住并回填。".to_string());
    if request.dry_run {
        warnings.push("预览模式：只打印命令，不实际修改系统。".to_string());
    }

    Ok(PlanInfo {
        description: format!(
            "安装 Go {version}，版本工具：{}，下载源：{}",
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

    #[test]
    fn version_manager_go_bin_dirs_are_resolved() {
        let home = utils::home_dir().unwrap();
        assert_eq!(go_bin_dir(GoManager::Direct, "1.27.5"), None);
        assert_eq!(
            go_bin_dir(GoManager::G, "1.27.5"),
            Some(home.join(".g").join("go").join("bin"))
        );
        assert_eq!(
            go_bin_dir(GoManager::Gvm, "go1.27.5"),
            Some(home.join(".gvm").join("gos").join("go1.27.5").join("bin"))
        );
    }

    fn plan_for(vm: &str, mirror: &str, version: &str) -> GoRequest {
        GoRequest {
            plan: GoPlan {
                manager: if cfg!(target_os = "windows") {
                    "winget"
                } else {
                    "brew"
                }
                .to_string(),
                version_manager: vm.to_string(),
                go_version: version.to_string(),
                mirror: Some(mirror.to_string()),
                install_method: Some("binary".to_string()),
                network: None,
                skip_system: false,
            },
            dry_run: true,
        }
    }

    #[test]
    fn mirror_values_have_collector_prefix_for_g() {
        assert!(
            mirror("google-cn")
                .unwrap()
                .g_mirror
                .starts_with("official|")
        );
        assert!(
            mirror("aliyun")
                .unwrap()
                .g_mirror
                .starts_with("fancyindex|")
        );
        assert!(mirror("ustc").unwrap().g_mirror.starts_with("autoindex|"));
    }

    #[test]
    fn missing_mirror_is_rejected() {
        let mut request = plan_for("g", "google-cn", "1.24.0");
        request.plan.mirror = None;
        assert!(validate(&request).is_err());
    }

    #[test]
    fn version_dir_matches_exact_and_major_prefix() {
        assert!(super::version_dir_matches("1.27.5", "1.27.5"));
        assert!(super::version_dir_matches("1.27.5", "1.27"));
        assert!(!super::version_dir_matches("1.27.5", "1.2"));
        assert!(!super::version_dir_matches("1.26.12", "1.27"));
    }

    #[test]
    fn version_normalization_accepts_go_prefix() {
        let request = plan_for("g", "google-cn", "go1.24");
        let (_, _, version) = validate(&request).unwrap();
        assert_eq!(version, "1.24");
    }

    #[test]
    fn invalid_version_is_rejected() {
        let request = plan_for("g", "google-cn", "latest");
        assert!(validate(&request).is_err());
    }

    #[test]
    fn gvm_is_rejected_on_windows() {
        let request = plan_for("gvm", "google-cn", "1.24.0");
        let result = validate(&request);
        if cfg!(target_os = "windows") {
            assert!(result.is_err());
        } else {
            assert!(result.is_ok());
        }
    }

    #[test]
    fn g_plan_uses_selected_mirror() {
        let request = plan_for("g", "aliyun", "1.24.0");
        let info = plan(&request).unwrap();
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("fancyindex|https://mirrors.aliyun.com/golang/"))
        );
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("g install 1.24.0"))
        );
    }

    #[test]
    fn gvm_major_version_kept_full_version_untouched() {
        // 完整补丁版本不应被解析函数改写（避免误请求网络或改错版本）。
        assert_eq!(resolve_gvm_version("1.24.0"), "1.24.0");
        assert_eq!(resolve_gvm_version("1.27.5"), "1.27.5");
        assert_eq!(resolve_gvm_version("go1.24.0"), "go1.24.0");
    }

    #[test]
    fn gvm_latest_patch_version_from_full_json() {
        // 官方默认 JSON 只含最近版本；include=all 才会包含旧系列，这里用片段验证解析。
        let json = r#"[
            {"version":"go1.27.5"},
            {"version":"go1.24.13"},
            {"version":"go1.24.12"}
        ]"#;
        assert_eq!(
            latest_patch_version(json, "1.24"),
            Some("1.24.13".to_string())
        );
        assert_eq!(latest_patch_version(json, "1.25"), None);
        assert_eq!(latest_patch_version("not json", "1.24"), None);
    }

    #[test]
    fn gvm_plan_uses_binary_option() {
        let request = plan_for("gvm", "google-cn", "1.24.0");
        let info = plan(&request).unwrap();
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("gvm install go1.24.0 -B"))
        );
    }

    #[test]
    fn direct_plan_does_not_mention_version_tools() {
        let request = plan_for("direct", "google-cn", "1.24.0");
        let info = plan(&request).unwrap();
        assert!(info.commands.iter().all(|line| !line.contains("g install")));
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

    #[test]
    fn gvm_repo_url_overseas_is_official() {
        assert_eq!(gvm_repo_url(true), "https://github.com/moovweb/gvm.git");
    }

    #[test]
    fn plan_marks_network_environment() {
        let mut request = plan_for("gvm", "google-cn", "1.24.0");
        request.plan.network = Some("overseas".to_string());
        let info = plan(&request).unwrap();
        assert!(info.features.iter().any(|f| f.contains("海外官方直连")));
        assert!(
            info.commands
                .iter()
                .any(|c| c.contains("github.com/moovweb/gvm.git"))
        );
    }
}
