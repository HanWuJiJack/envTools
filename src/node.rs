//! Node.js 工具链：fnm（版本管理与目录自动切换）+ nrm（registry 源管理）。
//! nvm 仅作为 macOS 兼容方案保留。所有步骤都是幂等的，可重复执行。

use crate::brew_source::{self, BrewSource};
use crate::manager::PackageManager;
use crate::platform;
use crate::utils::{self, is_dry_run};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[allow(dead_code)]
const NVM_VERSION: &str = "v0.41.0";
const FNM_SCRIPT: &str = "curl -fsSL https://fnm.vercel.app/install | bash -s -- --skip-shell";
const NVM_SCRIPT: &str =
    "curl -o- https://raw.githubusercontent.com/nvm-sh/nvm/v0.41.0/install.sh | bash";

/// nvm 安装脚本地址：海外官方直连；国内走 gh-proxy 代理（raw.githubusercontent.com 常被墙）。
fn nvm_install_script(overseas: bool) -> String {
    if overseas {
        NVM_SCRIPT.to_string()
    } else {
        "curl -o- https://gh-proxy.com/https://raw.githubusercontent.com/nvm-sh/nvm/v0.41.0/install.sh | bash".to_string()
    }
}

/// fnm 预编译二进制：固定版本与官方 SHA256，校验通过后才安装，避免加速代理被篡改。
const FNM_BINARY_VERSION: &str = "v1.39.0";
const FNM_BINARY_SHA256: &str = "f046483e85c53b3278efe49a3620c8680f22efa58a8dabfd03eafc6b59b31a25";
/// GitHub Release CDN 在部分网络不可达，用公开加速代理拉取；二进制仍以官方 SHA256 校验。
/// 代理可用性会动态变化，依次尝试，任一成功且校验通过即可。
const FNM_BINARY_PROXIES: [&str; 3] = [
    "https://gh-proxy.com",
    "https://ghproxy.net",
    "https://ghfast.top",
];
/// fnm 下载 Node 二进制的镜像。nodejs.org 在国内常不可达，用 npmmirror 的 Node 镜像加速；
/// 该地址会在安装日志中明确打印，保持透明。
const NODE_DIST_MIRROR: &str = "https://npmmirror.com/mirrors/node";

/// fnm 安装方式，由用户主动选择，不设默认。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FnmInstallMethod {
    /// 通过所选包管理器安装（brew 在 macOS 13 等旧版上会源码编译，很慢）。
    Brew,
    /// 直接下载 fnm 官方预编译二进制，绕开源码编译。
    Binary,
}

impl FnmInstallMethod {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "brew" => Some(FnmInstallMethod::Brew),
            "binary" => Some(FnmInstallMethod::Binary),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            FnmInstallMethod::Brew => "brew",
            FnmInstallMethod::Binary => "binary",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            FnmInstallMethod::Brew => "包管理器编译安装",
            FnmInstallMethod::Binary => "官方预编译二进制（推荐）",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            FnmInstallMethod::Brew => {
                "用所选包管理器安装；旧版 macOS 没有预编译 bottle，会退化为源码编译，耗时较长。"
            }
            FnmInstallMethod::Binary => {
                "直接下载 fnm 官方发布包并校验 SHA256，绕开源码编译；仅适用于 macOS。"
            }
        }
    }

    pub fn available() -> Vec<Self> {
        vec![FnmInstallMethod::Binary, FnmInstallMethod::Brew]
    }
}

fn fnm_binary_url(overseas: bool) -> String {
    let path = format!(
        "https://github.com/Schniz/fnm/releases/download/{FNM_BINARY_VERSION}/fnm-macos.zip"
    );
    if overseas {
        return path;
    }
    format!("{}/{}", FNM_BINARY_PROXIES[0].trim_end_matches('/'), path)
}

/// 候选下载地址：海外只给官方直连；国内给所有加速代理 + 官方兜底。
fn fnm_binary_urls(overseas: bool) -> Vec<String> {
    let path = format!(
        "https://github.com/Schniz/fnm/releases/download/{FNM_BINARY_VERSION}/fnm-macos.zip"
    );
    if overseas {
        return vec![path];
    }
    let mut urls: Vec<String> = FNM_BINARY_PROXIES
        .iter()
        .map(|proxy| format!("{}/{}", proxy.trim_end_matches('/'), path))
        .collect();
    urls.push(path);
    urls
}

/// nrm 内置源，id 与 `nrm use <id>` 一一对应。
pub const REGISTRIES: [(&str, &str); 7] = [
    ("npm", "https://registry.npmjs.org/"),
    ("taobao", "https://registry.npmmirror.com/"),
    ("tencent", "https://mirrors.tencent.com/npm/"),
    ("huawei", "https://repo.huaweicloud.com/repository/npm/"),
    ("yarn", "https://registry.yarnpkg.com/"),
    ("cnpm", "https://r.cnpmjs.org/"),
    // npmmirror 之前误指向 skimdb（下载统计接口，非 npm registry），会导致装包失败。
    // 修正为 npmmirror 官方 registry；nrm 中对应内置 id 为 taobao，见 nrm_registry_id()。
    ("npmmirror", "https://registry.npmmirror.com/"),
];

/// 把本工具的源 id 映射为 nrm 能识别的内置 id。
/// nrm 的内置 id 是 npm/yarn/taobao/cnpm/tencent/huawei/npmMirror（驼峰），且 npmMirror 指向无效的 skimdb，
/// 因此 npmmirror 统一用 taobao，避免 `nrm use` 找不到 id 或切到不可用源。
fn nrm_registry_id(id: &str) -> &str {
    match id {
        "npmmirror" => "taobao",
        other => other,
    }
}

/// nrm 2.x / 1.4+ 要求 Node >= 18，旧版本线（如 Node 16）装最新 nrm 会产生大量
/// EBADENGINE 警告，且部分依赖在新 runtime 上行为异常。按 Node 版本选择兼容包。
fn nrm_package_spec(version: &str) -> &'static str {
    let major = version
        .trim()
        .trim_start_matches(|c: char| !c.is_ascii_digit())
        .split('.')
        .next()
        .and_then(|part| part.parse::<u32>().ok())
        .unwrap_or(0);
    if major > 0 && major < 18 {
        "nrm@1.3.1"
    } else {
        "nrm"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VersionManager {
    Fnm,
    Nvm,
}

impl VersionManager {
    pub fn id(self) -> &'static str {
        match self {
            VersionManager::Fnm => "fnm",
            VersionManager::Nvm => "nvm",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            VersionManager::Fnm => "fnm",
            VersionManager::Nvm => "nvm",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            VersionManager::Fnm => "Rust 编写，跨平台，支持进入目录自动切换版本（推荐）",
            VersionManager::Nvm => "生态成熟，仅 macOS / Linux，不支持目录自动切换（兼容方案）",
        }
    }

    pub fn available() -> Vec<Self> {
        #[cfg(target_os = "windows")]
        {
            vec![VersionManager::Fnm]
        }
        #[cfg(not(target_os = "windows"))]
        {
            vec![VersionManager::Fnm, VersionManager::Nvm]
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "fnm" => Some(VersionManager::Fnm),
            "nvm" => Some(VersionManager::Nvm),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct NodePlan {
    /// 用于安装 fnm 的包管理器 id
    pub manager: String,
    /// fnm 或 nvm
    pub version_manager: String,
    /// Node 版本号，如 22 / 20.19.0
    pub node_version: String,
    /// nrm 源 id，如 taobao
    pub registry: String,
    /// 用户主动选择的 Homebrew 源 id；使用 brew 时必填，不接受默认。
    #[serde(default)]
    pub brew_source: Option<String>,
    /// fnm 安装方式：brew（源码编译）/ binary（官方预编译二进制，走加速代理）。
    /// 使用 brew + fnm 且 fnm 未安装时必填，不接受默认。
    #[serde(default)]
    pub fnm_install_method: Option<String>,
    /// 顶部网络环境：overseas 走官方直连，其余（国内/缺省）走 gh 加速代理。
    #[serde(default)]
    pub network: Option<String>,
    #[serde(default)]
    pub skip_system: bool,
}

impl NodePlan {
    pub fn overseas(&self) -> bool {
        utils::is_overseas(self.network.as_deref())
    }
}

#[derive(Serialize)]
pub struct ManagerOption {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub installed: bool,
    pub recommended: bool,
}

#[derive(Serialize)]
pub struct RegistryOption {
    pub id: &'static str,
    pub url: &'static str,
}

#[derive(Serialize)]
pub struct FnmMethodOption {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

#[derive(Serialize)]
pub struct StatusInfo {
    pub version_managers: Vec<ManagerOption>,
    pub fnm_install_methods: Vec<FnmMethodOption>,
    pub registries: Vec<RegistryOption>,
    pub fnm_installed: bool,
    pub nvm_installed: bool,
    pub nrm_installed: bool,
    pub node_installed: bool,
    pub current_node: Option<String>,
    pub current_registry: Option<String>,
    pub installed_versions: Vec<String>,
}

pub fn status_info() -> StatusInfo {
    let version_managers = VersionManager::available()
        .into_iter()
        .map(|vm| ManagerOption {
            id: vm.id(),
            label: vm.label(),
            description: vm.description(),
            installed: match vm {
                VersionManager::Fnm => fnm_installed(),
                VersionManager::Nvm => nvm_installed(),
            },
            recommended: vm == VersionManager::Fnm,
        })
        .collect();

    let fnm_install_methods = FnmInstallMethod::available()
        .into_iter()
        .filter(|method| method != &FnmInstallMethod::Binary || cfg!(target_os = "macos"))
        .map(|method| FnmMethodOption {
            id: method.id(),
            label: method.label(),
            description: method.description(),
        })
        .collect();

    let registries = REGISTRIES
        .iter()
        .map(|(id, url)| RegistryOption { id, url })
        .collect();

    StatusInfo {
        version_managers,
        fnm_install_methods,
        registries,
        fnm_installed: fnm_installed(),
        nvm_installed: nvm_installed(),
        nrm_installed: utils::command_exists("nrm"),
        node_installed: utils::command_exists("node"),
        current_node: silent_output("node", &["-v"]),
        current_registry: silent_output("nrm", &["current"]),
        installed_versions: installed_versions(),
    }
}

fn nvm_installed() -> bool {
    match utils::home_dir() {
        Ok(home) => home.join(".nvm").join("nvm.sh").is_file(),
        Err(_) => false,
    }
}

fn installed_versions() -> Vec<String> {
    let Some(output) = silent_output("fnm", &["list"]) else {
        return Vec::new();
    };

    output
        .lines()
        .flat_map(|line| line.split_whitespace())
        .filter(|token| {
            token.starts_with('v')
                && token[1..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit())
        })
        .map(|token| token.to_string())
        .collect()
}

fn silent_output(program: &str, args: &[&str]) -> Option<String> {
    if is_dry_run() {
        return None;
    }

    Command::new(program)
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// 校验请求参数，返回解析后的包管理器与版本管理器。
pub fn validate(plan: &NodePlan) -> Result<(PackageManager, VersionManager)> {
    let manager = PackageManager::parse_id(&plan.manager)
        .with_context(|| format!("未知的包管理器：{}", plan.manager))?;
    let valid = (manager.is_macos() && cfg!(target_os = "macos"))
        || (manager.is_windows() && cfg!(target_os = "windows"));
    if !valid {
        bail!("包管理器 {} 不适用于当前系统", manager.label());
    }

    // 使用 Homebrew 时，源必须由用户主动选择，绝不套用默认值。
    if manager == PackageManager::Brew {
        let chosen = plan
            .brew_source
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("请先主动选择 Homebrew 源，再开始安装"))?;
        if BrewSource::parse(chosen).is_none() {
            bail!("未知的 Homebrew 源：{chosen}");
        }
    }

    let version_manager = VersionManager::parse(&plan.version_manager)
        .with_context(|| format!("未知的版本管理工具：{}", plan.version_manager))?;
    if version_manager == VersionManager::Nvm && cfg!(target_os = "windows") {
        bail!("nvm 原生不支持 Windows，请选择 fnm");
    }

    // brew + fnm 时安装方式必须由用户主动选择，绝不套用默认值。
    // 但若 fnm 已安装（安装步骤会被跳过），则无需选择，与前端显示逻辑保持一致。
    let fnm_method = match version_manager {
        VersionManager::Fnm if manager == PackageManager::Brew => {
            match plan.fnm_install_method.as_deref() {
                Some(chosen) => {
                    let method = FnmInstallMethod::parse(chosen)
                        .ok_or_else(|| anyhow::anyhow!("未知的 fnm 安装方式：{chosen}"))?;
                    if method == FnmInstallMethod::Binary && cfg!(target_os = "windows") {
                        bail!("fnm 预编译二进制方式当前仅支持 macOS，请选择包管理器安装");
                    }
                    Some(method)
                }
                None if !fnm_installed() => {
                    bail!("请先主动选择 fnm 安装方式（预编译二进制 / 包管理器编译），再开始安装");
                }
                None => None,
            }
        }
        _ => None,
    };
    let _ = fnm_method;

    let version = plan.node_version.trim();
    if version.is_empty()
        || version.len() > 24
        || !version.chars().all(|c| c.is_ascii_digit() || c == '.')
        || version.starts_with('.')
        || version.ends_with('.')
        || version.contains("..")
    {
        bail!(
            "Node 版本格式无效：{}（示例：22 或 20.19.0）",
            plan.node_version
        );
    }

    let registry = plan.registry.trim().to_ascii_lowercase();
    if !REGISTRIES.iter().any(|(id, _)| *id == registry) {
        bail!("未知的 npm 源：{}", plan.registry);
    }

    Ok((manager, version_manager))
}

/// 完整初始化：安装版本管理器 → 配置 shell 自动切换 → 安装 Node → 安装 nrm → 切源。
pub fn setup(plan: &NodePlan) -> Result<()> {
    let (manager, version_manager) = validate(plan)?;
    let version = plan.node_version.trim();

    utils::step(&format!(
        "Node.js 环境初始化：{} + Node {version} + nrm（源 {}）",
        version_manager.label(),
        plan.registry
    ));

    if manager == PackageManager::Brew {
        brew_source::use_selected(
            plan.brew_source
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("未提供 Homebrew 源，已中止安装"))?,
        )?;
    }

    if !plan.skip_system {
        platform::install_prerequisites(manager)?;
    } else {
        utils::warn("已跳过系统前置依赖检查");
    }

    match version_manager {
        VersionManager::Fnm => {
            install_fnm(manager, plan.fnm_install_method.as_deref(), plan.overseas())?
        }
        VersionManager::Nvm => install_nvm(plan.overseas())?,
    }

    configure_shell(version_manager)?;
    install_node(version_manager, version, plan.overseas())?;
    install_nrm(version_manager, version)?;
    switch_registry(version_manager, version, &plan.registry)?;
    verify(version_manager, version)
}

/// 仅切换 / 安装 Node 版本。
pub fn switch_version(plan: &NodePlan) -> Result<()> {
    let (_, version_manager) = validate(plan)?;
    let version = plan.node_version.trim();

    utils::step(&format!(
        "切换 Node 版本：{} → {version}",
        version_manager.label()
    ));
    ensure_version_manager(plan, version_manager)?;
    install_node(version_manager, version, plan.overseas())?;
    verify(version_manager, version)
}

/// 仅切换 npm registry 源。
pub fn switch_source(plan: &NodePlan) -> Result<()> {
    let (_, version_manager) = validate(plan)?;
    let version = plan.node_version.trim();

    if !utils::command_exists("nrm") {
        utils::info("nrm 未安装，先安装 nrm");
        install_nrm(version_manager, version)?;
    }
    switch_registry(version_manager, version, &plan.registry)?;
    Ok(())
}

fn ensure_version_manager(plan: &NodePlan, version_manager: VersionManager) -> Result<()> {
    let manager = PackageManager::parse_id(&plan.manager)
        .with_context(|| format!("未知的包管理器：{}", plan.manager))?;
    match version_manager {
        VersionManager::Fnm => {
            install_fnm(manager, plan.fnm_install_method.as_deref(), plan.overseas())
        }
        VersionManager::Nvm => install_nvm(plan.overseas()),
    }
}

/// fnm 预编译包装在 ~/.local/bin；服务重启后该目录不在进程 PATH，
/// 单靠 command_exists 会误判为未安装并重复下载。
fn fnm_binary_path() -> Option<PathBuf> {
    utils::home_dir()
        .ok()
        .map(|home| home.join(".local").join("bin").join("fnm"))
}

fn fnm_installed() -> bool {
    utils::command_exists("fnm") || fnm_binary_path().is_some_and(|path| path.is_file())
}

fn install_fnm(manager: PackageManager, method: Option<&str>, overseas: bool) -> Result<()> {
    if fnm_installed() {
        utils::info("fnm 已安装，跳过");
        if let Some(dir) = fnm_binary_path().and_then(|path| path.parent().map(PathBuf::from)) {
            utils::prepend_path(&dir);
        }
        add_manager_paths(manager)?;
        return Ok(());
    }

    // validate() 已强制 brew + fnm 场景显式选择；此处覆盖非 brew 包管理器。
    let method = method
        .and_then(FnmInstallMethod::parse)
        .unwrap_or(FnmInstallMethod::Brew);

    match method {
        FnmInstallMethod::Binary => install_fnm_binary(overseas)?,
        FnmInstallMethod::Brew => {
            utils::step(&format!("安装 fnm（{}）", manager.label()));
            let (program, args) = fnm_install_args(manager);
            let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
            utils::run_command(program, &borrowed)?;
        }
    }
    add_manager_paths(manager)?;

    if !is_dry_run() && !utils::command_exists("fnm") {
        utils::warn("当前进程尚未找到 fnm，已补充常见安装路径；若仍不可用请重新打开终端");
    }
    Ok(())
}

/// 计算文件的 SHA256（hex）。
fn sha256_of(path: &std::path::Path) -> Result<String> {
    let output = Command::new("shasum")
        .args(["-a", "256"])
        .arg(path)
        .output()
        .with_context(|| "无法计算文件 SHA256，请确认系统自带 shasum")?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string())
}

/// 下载 fnm 官方预编译二进制，校验 SHA256 后安装到 ~/.local/bin，绕开 brew 源码编译。
/// 代理可用性动态变化：依次尝试多个代理，下载后立即校验，失败自动切换下一个。
fn install_fnm_binary(overseas: bool) -> Result<()> {
    utils::step(&format!(
        "安装 fnm（官方预编译二进制，{}）",
        if overseas {
            "海外官方直连"
        } else {
            "国内加速代理"
        }
    ));

    let urls = fnm_binary_urls(overseas);
    let archive = utils::temp_path("fnm-macos.zip");

    if is_dry_run() {
        utils::info(&format!(
            "[dry-run] 将依次尝试 {} 下载官方 fnm 包并校验 SHA256 后解压安装到 ~/.local/bin/fnm",
            urls.join(" / ")
        ));
        return Ok(());
    }

    // 依次尝试各代理；--speed-time/--speed-limit 让停滞下载快速失败以便切换。
    let mut downloaded = false;
    let mut last_error = String::new();
    for url in &urls {
        utils::info(&format!("尝试下载：{url}"));
        let archive_str = archive.to_string_lossy();
        let result = Command::new("curl")
            .args([
                "-fL",
                "--connect-timeout",
                "15",
                "--max-time",
                "120",
                "--speed-time",
                "15",
                "--speed-limit",
                "30720",
                "-o",
                archive_str.as_ref(),
                url,
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .status();
        match result {
            Ok(status) if status.success() => match sha256_of(&archive) {
                Ok(digest) if digest == FNM_BINARY_SHA256 => {
                    utils::success(&format!(
                        "下载并校验通过（{FNM_BINARY_VERSION}，SHA256 {digest}）"
                    ));
                    downloaded = true;
                    break;
                }
                Ok(digest) => {
                    last_error = format!("{url} 下载文件 SHA256 不匹配：{digest}");
                    utils::warn(&format!("{last_error}，尝试下一个地址"));
                    continue;
                }
                Err(error) => {
                    last_error = format!("计算 SHA256 失败：{error:#}");
                    utils::warn(&last_error);
                    continue;
                }
            },
            Ok(status) => {
                last_error = format!("下载失败（curl 退出码 {:?}）", status.code());
            }
            Err(error) => {
                last_error = format!("curl 启动失败：{error}");
            }
        }
        utils::warn(&format!("{last_error}，尝试下一个地址"));
    }

    if !downloaded {
        bail!("所有下载地址均失败，最后一次错误：{last_error}");
    }

    let extract_dir = utils::temp_path("fnm-extract");
    let _ = fs::remove_dir_all(&extract_dir);
    fs::create_dir_all(&extract_dir)?;
    let archive_str = archive.to_string_lossy();
    let extract_str = extract_dir.to_string_lossy();
    utils::run_command(
        "unzip",
        &["-o", "-q", archive_str.as_ref(), "-d", extract_str.as_ref()],
    )?;

    let bin_dir = utils::home_dir()?.join(".local").join("bin");
    fs::create_dir_all(&bin_dir)?;
    let target = bin_dir.join("fnm");
    fs::copy(extract_dir.join("fnm"), &target)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755))?;
    }
    utils::prepend_path(&bin_dir);
    utils::success(&format!("fnm 已安装到 {}", target.display()));
    Ok(())
}

fn fnm_install_args(manager: PackageManager) -> (&'static str, Vec<String>) {
    match manager {
        PackageManager::Brew => ("brew", vec!["install".into(), "fnm".into()]),
        // MacPorts 没有 fnm port，使用官方脚本并跳过其自带的 shell 写入（由本工具幂等接管）。
        PackageManager::Port => ("/bin/bash", vec!["-c".into(), FNM_SCRIPT.into()]),
        PackageManager::Winget => (
            "winget",
            vec![
                "install".into(),
                "--id".into(),
                "Schniz.fnm".into(),
                "--exact".into(),
                "--accept-package-agreements".into(),
                "--accept-source-agreements".into(),
                "--disable-interactivity".into(),
            ],
        ),
        PackageManager::Scoop => ("scoop", vec!["install".into(), "fnm".into()]),
        PackageManager::Chocolatey => ("choco", vec!["install".into(), "fnm".into(), "-y".into()]),
    }
}

fn install_nvm(overseas: bool) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        let _ = overseas;
        bail!("nvm 原生不支持 Windows，请选择 fnm");
    }
    #[cfg(not(target_os = "windows"))]
    {
        if nvm_installed() {
            utils::info(&format!("nvm {NVM_VERSION} 已安装，跳过"));
            return Ok(());
        }

        let script = nvm_install_script(overseas);
        utils::step(&format!(
            "安装 nvm {NVM_VERSION}（{}）",
            if overseas {
                "海外官方直连"
            } else {
                "国内加速代理"
            }
        ));
        utils::run_command("/bin/bash", &["-c", &script])?;

        let nvm_dir = utils::home_dir()?.join(".nvm");
        utils::prepend_path(&nvm_dir);
        utils::warn("nvm 需要在新开的终端中生效，本工具已写入 shell 配置");
        Ok(())
    }
}

fn add_manager_paths(manager: PackageManager) -> Result<()> {
    let home = utils::home_dir()?;
    let mut paths: Vec<PathBuf> = vec![
        home.join(".fnm"),
        home.join(".local/share/fnm"),
        home.join("Library/Application Support/fnm"),
        home.join("AppData/Local/fnm"),
        home.join("AppData/Local/Microsoft/WinGet/Links"),
        home.join("scoop/shims"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from(r"C:\ProgramData\chocolatey\bin"),
    ];

    paths.extend(match manager {
        PackageManager::Port => vec![PathBuf::from("/opt/local/bin")],
        _ => Vec::new(),
    });

    for path in paths {
        if path.is_dir() {
            utils::prepend_path(&path);
        }
    }
    Ok(())
}

/// 幂等写入 shell 配置：已存在 devkit 标记块时先替换，避免重复执行产生多行加载。
fn configure_shell(vm: VersionManager) -> Result<()> {
    if vm == VersionManager::Nvm && cfg!(target_os = "windows") {
        bail!("nvm 原生不支持 Windows，请选择 fnm");
    }

    let (profile, block) = shell_profile_and_block(vm)?;
    let marker = match vm {
        VersionManager::Fnm => ("# >>> devkit fnm >>>", "# <<< devkit fnm <<<"),
        VersionManager::Nvm => ("# >>> devkit nvm >>>", "# <<< devkit nvm <<<"),
    };

    if is_dry_run() {
        utils::info(&format!("[dry-run] 将写入 {}：", profile.display()));
        for line in block.lines() {
            utils::info(&format!("    {line}"));
        }
        return Ok(());
    }

    let existing = fs::read_to_string(&profile).unwrap_or_default();
    let updated = replace_block(&existing, marker.0, marker.1, &block);
    if let Some(parent) = profile.parent() {
        fs::create_dir_all(parent).with_context(|| format!("无法创建目录 {}", parent.display()))?;
    }
    fs::write(&profile, updated)
        .with_context(|| format!("无法写入 shell 配置 {}", profile.display()))?;

    utils::success(&format!("已配置 {}（进入目录自动切换）", profile.display()));
    Ok(())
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

#[cfg(target_os = "windows")]
fn shell_profile_and_block(vm: VersionManager) -> Result<(PathBuf, String)> {
    if vm == VersionManager::Nvm {
        bail!("nvm 原生不支持 Windows，请选择 fnm");
    }
    let home = utils::home_dir()?;
    let profile = home
        .join("Documents")
        .join("PowerShell")
        .join("Microsoft.PowerShell_profile.ps1");

    let block = [
        "# >>> devkit fnm >>>",
        "fnm env --use-on-cd --shell powershell | Out-String | Invoke-Expression",
        "# <<< devkit fnm <<<",
    ]
    .join("\n");

    Ok((profile, block))
}

#[cfg(not(target_os = "windows"))]
fn shell_profile_and_block(vm: VersionManager) -> Result<(PathBuf, String)> {
    let shell = std::env::var("SHELL").unwrap_or_default();
    let profile_name = if shell.ends_with("zsh") {
        ".zshrc"
    } else {
        ".bashrc"
    };
    let shell_name = if shell.ends_with("zsh") {
        "zsh"
    } else {
        "bash"
    };
    let profile = utils::home_dir()?.join(profile_name);

    let block = match vm {
        VersionManager::Fnm => [
            "# >>> devkit fnm >>>",
            &format!("eval \"$(fnm env --use-on-cd --shell {shell_name})\""),
            "# <<< devkit fnm <<<",
        ]
        .join("\n"),
        VersionManager::Nvm => [
            "# >>> devkit nvm >>>",
            "export NVM_DIR=\"$HOME/.nvm\"",
            "[ -s \"$NVM_DIR/nvm.sh\" ] && \\. \"$NVM_DIR/nvm.sh\"",
            "[ -s \"$NVM_DIR/bash_completion\" ] && \\. \"$NVM_DIR/bash_completion\"",
            "# <<< devkit nvm <<<",
        ]
        .join("\n"),
    };

    Ok((profile, block))
}

fn install_node(vm: VersionManager, version: &str, overseas: bool) -> Result<()> {
    match vm {
        VersionManager::Fnm => {
            utils::step(&format!("安装 Node {version}（fnm）并设为默认版本"));
            let dist_mirror = if overseas {
                "https://nodejs.org/dist"
            } else {
                NODE_DIST_MIRROR
            };
            utils::info(&format!("Node 二进制下载镜像：{dist_mirror}"));
            let envs = [("FNM_NODE_DIST_MIRROR", dist_mirror)];
            utils::run_command_env("fnm", &["install", version], &envs)?;
            utils::run_command("fnm", &["default", version])?;
        }
        VersionManager::Nvm => {
            utils::step(&format!("安装 Node {version}（nvm）并设为默认版本"));
            // nvm 用 NVM_NODEJS_ORG_MIRROR 覆盖二进制下载源；国内直连 nodejs.org 极慢，
            // 实测必须显式设镜像才会走 npmmirror，否则会卡在下载（用户曾因此取消）。
            let dist_mirror = if overseas {
                "https://nodejs.org/dist"
            } else {
                NODE_DIST_MIRROR
            };
            utils::info(&format!("Node 二进制下载镜像：{dist_mirror}"));
            let script = format!(
                "export NVM_DIR=\"$HOME/.nvm\"; export NVM_NODEJS_ORG_MIRROR=\"{dist_mirror}\"; . \"$NVM_DIR/nvm.sh\" && nvm install {version} && nvm alias default {version}"
            );
            utils::run_command("/bin/bash", &["-c", &script])?;
        }
    }
    Ok(())
}

fn install_nrm(vm: VersionManager, version: &str) -> Result<()> {
    if utils::command_exists("nrm") {
        utils::info("nrm 已安装，跳过");
        return Ok(());
    }
    let spec = nrm_package_spec(version);
    utils::step(&format!("安装 nrm（npm registry 管理工具，{spec}）"));
    // 用国内镜像装 nrm 本身，避免官方 registry 在国内缓慢；装完再切到用户所选源。
    let envs = [("npm_config_registry", "https://registry.npmmirror.com/")];
    match vm {
        VersionManager::Fnm => {
            let using = format!("--using={version}");
            utils::run_command_env(
                "fnm",
                &["exec", &using, "npm", "install", "-g", spec],
                &envs,
            )?;
        }
        VersionManager::Nvm => {
            let script = format!(
                "export NVM_DIR=\"$HOME/.nvm\"; . \"$NVM_DIR/nvm.sh\" && npm install -g {spec}"
            );
            utils::run_command_env("/bin/bash", &["-c", &script], &envs)?;
        }
    }
    Ok(())
}

/// 根据源 id 取 registry URL。
fn registry_url(id: &str) -> Option<&'static str> {
    REGISTRIES
        .iter()
        .find(|(source_id, _)| *source_id == id)
        .map(|(_, url)| *url)
}

/// 切源的标准方式：nrm use（写 ~/.npmrc）。
fn switch_registry_via_nrm(vm: VersionManager, version: &str, registry: &str) -> Result<()> {
    let nrm_id = nrm_registry_id(registry);
    match vm {
        VersionManager::Fnm => {
            let using = format!("--using={version}");
            utils::run_command("fnm", &["exec", &using, "nrm", "use", nrm_id])?;
            // `nrm current` 只是自检；受限环境下读取源配置可能失败，不能因此判定切源失败。
            utils::run_command_soft("fnm", &["exec", &using, "nrm", "current"]);
        }
        VersionManager::Nvm => {
            let script = format!(
                "export NVM_DIR=\"$HOME/.nvm\"; . \"$NVM_DIR/nvm.sh\" && nrm use {nrm_id} && {{ nrm current || true; }}"
            );
            utils::run_command("/bin/bash", &["-c", &script])?;
        }
    }
    Ok(())
}

/// 降级切源：把 npm_config_registry 写入 shell profile 的幂等块。
/// 用于 ~/.npmrc 被沙盒保护、nrm 无法写入的环境（写 .zshrc/.bashrc 不受保护）。
fn switch_registry_via_profile(registry: &str) -> Result<()> {
    let url = registry_url(registry).ok_or_else(|| anyhow::anyhow!("未知的 npm 源：{registry}"))?;
    let home = utils::home_dir()?;
    let shell = std::env::var("SHELL").unwrap_or_default();
    let profile = home.join(if shell.ends_with("zsh") {
        ".zshrc"
    } else {
        ".bashrc"
    });
    let marker = (
        "# >>> devkit npm registry >>>",
        "# <<< devkit npm registry <<<",
    );
    let block = format!(
        "{}\nexport npm_config_registry=\"{url}\"\n{}",
        marker.0, marker.1
    );

    if is_dry_run() {
        utils::info(&format!("[dry-run] 将写入 {}：", profile.display()));
        utils::info(&format!("    export npm_config_registry=\"{url}\""));
        return Ok(());
    }

    let existing = fs::read_to_string(&profile).unwrap_or_default();
    let updated = replace_block(&existing, marker.0, marker.1, &block);
    fs::write(&profile, updated)
        .with_context(|| format!("无法写入 shell 配置 {}", profile.display()))?;
    utils::success(&format!(
        "已通过 {} 设置 npm 源为 {registry}（新终端生效）",
        profile.display()
    ));
    Ok(())
}

/// 探测 ~/.npmrc 是否可写（以只读追加方式打开，不改变内容）。
fn npmrc_writable() -> bool {
    use std::fs::OpenOptions;
    let Ok(home) = utils::home_dir() else {
        return false;
    };
    OpenOptions::new()
        .append(true)
        .open(home.join(".npmrc"))
        .is_ok()
}

fn switch_registry(vm: VersionManager, version: &str, registry: &str) -> Result<()> {
    let registry = registry.trim().to_ascii_lowercase();
    utils::step(&format!("切换 npm 源：{registry}"));

    if !is_dry_run() && !npmrc_writable() {
        // ~/.npmrc 被沙盒保护时 nrm 必然失败，直接用 shell 配置方式，避免无谓报错。
        utils::warn("检测到 ~/.npmrc 不可写（可能受沙盒保护），改用 shell 配置方式设置 npm 源");
        return switch_registry_via_profile(&registry);
    }

    // 标准方式；若仍因权限失败，降级到 shell profile 环境变量方式。
    match switch_registry_via_nrm(vm, version, &registry) {
        Ok(()) => Ok(()),
        Err(error) if !is_dry_run() => {
            utils::warn(&format!(
                "nrm 设置 npm 源失败（{error:#}），改用 shell 配置方式作为兜底"
            ));
            switch_registry_via_profile(&registry)
        }
        Err(error) => Err(error),
    }
}

fn verify(vm: VersionManager, version: &str) -> Result<()> {
    if is_dry_run() {
        utils::info(&format!(
            "[dry-run] 将验证 {} 版本、Node {version} 与当前 npm 源",
            vm.label()
        ));
        return Ok(());
    }

    utils::step("验证安装结果");
    match vm {
        VersionManager::Fnm => {
            utils::run_command("fnm", &["--version"])?;
            let using = format!("--using={version}");
            utils::run_command("fnm", &["exec", &using, "node", "-v"])?;
        }
        VersionManager::Nvm => {
            let script =
                "export NVM_DIR=\"$HOME/.nvm\"; . \"$NVM_DIR/nvm.sh\" && nvm --version && node -v"
                    .to_string();
            utils::run_command("/bin/bash", &["-c", &script])?;
        }
    }
    verify_registry(vm, version);

    utils::success(&format!(
        "Node 环境就绪：{} + nrm；重开终端后进入项目目录会自动切换版本",
        vm.label()
    ));
    Ok(())
}

/// npm 源自检只作为提示，不影响整体成功判定：
/// - 切源若走了 shell profile 兜底，源并不在 ~/.npmrc，nrm 读不到是预期的；
/// - 受限环境可能在读取源配置时触发文件策略拦截（如 Brokered file token policy）。
fn verify_registry(vm: VersionManager, version: &str) {
    if !npmrc_writable() {
        utils::info("npm 源已写入 shell 配置，新终端生效（当前环境不通过 nrm 校验）");
        return;
    }
    match vm {
        VersionManager::Fnm => {
            let using = format!("--using={version}");
            utils::run_command_soft("fnm", &["exec", &using, "nrm", "current"]);
        }
        VersionManager::Nvm => {
            utils::run_command_soft(
                "/bin/bash",
                &[
                    "-c",
                    "export NVM_DIR=\"$HOME/.nvm\"; . \"$NVM_DIR/nvm.sh\" && nrm current",
                ],
            );
        }
    }
}

/// 安装 fnm 的展示命令，页面与安装逻辑共用。
/// `method` 为 None 时按包管理器方式展示（供 status 接口使用）。
pub fn fnm_install_display(
    manager: PackageManager,
    method: Option<&str>,
    overseas: bool,
) -> String {
    match method.and_then(FnmInstallMethod::parse) {
        Some(FnmInstallMethod::Binary) => {
            format!(
                "curl -fL {} -o fnm-macos.zip && unzip && shasum -a 256 校验",
                fnm_binary_url(overseas)
            )
        }
        _ => {
            let (program, args) = fnm_install_args(manager);
            format!("{program} {}", args.join(" "))
        }
    }
}

#[derive(Serialize)]
pub struct PlanInfo {
    pub description: String,
    pub features: Vec<String>,
    pub commands: Vec<String>,
}

/// Node 流程的功能说明与具体操作，页面直接展示。
pub fn plan(
    manager: PackageManager,
    vm: VersionManager,
    version: &str,
    registry: &str,
    fnm_method: Option<FnmInstallMethod>,
    overseas: bool,
) -> PlanInfo {
    let (description, features) = match vm {
        VersionManager::Fnm => {
            let install_desc = match fnm_method {
                Some(FnmInstallMethod::Binary) => {
                    "下载 fnm 官方预编译二进制并校验 SHA256（绕开源码编译）".to_string()
                }
                _ => format!("按 {} 安装 fnm", manager.label()),
            };
            (
            "安装 fnm 管理 Node 版本，并用 nrm 统一管理 npm 源；shell 配置幂等写入，进入项目目录会自动切换版本。".to_string(),
            vec![
                format!("{install_desc}，并写入 fnm env --use-on-cd"),
                format!("安装 Node {version} 并设为默认版本"),
                format!("安装 nrm 并切换到 {registry} 源"),
                "装好后可随时切版本或切源，整条流程可重复执行".to_string(),
            ],
            )
        }
        VersionManager::Nvm => (
            "nvm 作为 macOS 兼容方案：安装 Node 版本并设为默认，配合 nrm 切换 npm 源；不支持 Windows 与目录自动切换。".to_string(),
            vec![
                format!("安装 nvm {NVM_VERSION} 并写入 shell 配置"),
                format!("安装 Node {version} 并设为默认版本"),
                format!("安装 nrm 并切换到 {registry} 源"),
                "新开终端后生效；如需目录自动切换请选择 fnm".to_string(),
            ],
        ),
    };

    PlanInfo {
        description,
        features,
        commands: preview_commands(manager, vm, version, registry, fnm_method, overseas),
    }
}

/// 供页面展示的完整命令预览。
pub fn preview_commands(
    manager: PackageManager,
    vm: VersionManager,
    version: &str,
    registry: &str,
    fnm_method: Option<FnmInstallMethod>,
    overseas: bool,
) -> Vec<String> {
    let version = version.trim();
    let registry = registry.trim().to_ascii_lowercase();
    let nrm_id = nrm_registry_id(&registry);
    let nrm_spec = nrm_package_spec(version);
    let mut commands = vec![format!(
        "# 前置检查：{}（Xcode CLT / Homebrew 等）",
        platform::current_os()
    )];

    match vm {
        VersionManager::Fnm => {
            match fnm_method {
                Some(FnmInstallMethod::Binary) => {
                    commands.push(format!(
                        "# 下载官方预编译包并校验 SHA256（{}）：{}",
                        if overseas {
                            "海外官方直连"
                        } else {
                            "国内加速代理"
                        },
                        fnm_binary_url(overseas)
                    ));
                    commands.push(format!(
                        "# 校验通过解压到 ~/.local/bin/fnm（官方 SHA256: {FNM_BINARY_SHA256}）"
                    ));
                }
                _ => {
                    let (program, args) = fnm_install_args(manager);
                    commands.push(format!("{program} {}", args.join(" ")));
                }
            }
            commands.push("# 写入 shell 配置（幂等）：fnm env --use-on-cd".to_string());
            let dist_mirror = if overseas {
                "https://nodejs.org/dist"
            } else {
                NODE_DIST_MIRROR
            };
            commands.push(format!("# Node 二进制下载镜像：{dist_mirror}"));
            commands.push(format!("export FNM_NODE_DIST_MIRROR=\"{dist_mirror}\""));
            commands.push(format!("fnm install {version}"));
            commands.push(format!("fnm default {version}"));
            commands.push(format!(
                "fnm exec --using={version} npm install -g {nrm_spec}"
            ));
            commands.push(format!("fnm exec --using={version} nrm use {nrm_id}"));
            commands.push(format!("fnm exec --using={version} node -v"));
        }
        VersionManager::Nvm => {
            commands.push(format!(
                "# nvm 安装脚本（{}）",
                if overseas {
                    "海外官方直连"
                } else {
                    "国内加速代理"
                }
            ));
            commands.push(nvm_install_script(overseas));
            commands.push("# 写入 shell 配置（幂等）：source $NVM_DIR/nvm.sh".to_string());
            let dist_mirror = if overseas {
                "https://nodejs.org/dist"
            } else {
                NODE_DIST_MIRROR
            };
            commands.push(format!("# Node 二进制下载镜像：{dist_mirror}"));
            commands.push(format!("export NVM_NODEJS_ORG_MIRROR=\"{dist_mirror}\""));
            commands.push(format!(
                "nvm install {version} && nvm alias default {version}"
            ));
            commands.push(format!("npm install -g {nrm_spec}"));
            commands.push(format!("nrm use {nrm_id}"));
        }
    }
    commands
}

/// 写入 shell 配置需要落盘，此处仅用于测试时拼接文本。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_block_is_idempotent() {
        let block = "# >>> devkit fnm >>>\neval x\n# <<< devkit fnm <<<";
        let once = replace_block(
            "# existing\n",
            "# >>> devkit fnm >>>",
            "# <<< devkit fnm <<<",
            block,
        );
        let twice = replace_block(&once, "# >>> devkit fnm >>>", "# <<< devkit fnm <<<", block);
        assert_eq!(twice.matches("# >>> devkit fnm >>>").count(), 1);
        assert!(twice.contains("# existing"));
    }

    #[test]
    fn registry_ids_are_lowercase() {
        for (id, _) in REGISTRIES {
            assert_eq!(*id, id.to_ascii_lowercase());
        }
    }

    #[test]
    fn nrm_spec_matches_node_version() {
        assert_eq!(nrm_package_spec("16.20.2"), "nrm@1.3.1");
        assert_eq!(nrm_package_spec("v14.21.3"), "nrm@1.3.1");
        assert_eq!(nrm_package_spec("18.20.0"), "nrm");
        assert_eq!(nrm_package_spec("22.11.0"), "nrm");
    }

    #[test]
    fn preview_uses_compatible_nrm_and_resolved_registry() {
        let commands = preview_commands(
            PackageManager::Brew,
            VersionManager::Fnm,
            "16.20.2",
            "npmmirror",
            None,
            false,
        );
        assert!(
            commands
                .iter()
                .any(|c| c.contains("npm install -g nrm@1.3.1"))
        );
        assert!(commands.iter().any(|c| c.contains("nrm use taobao")));
        assert!(!commands.iter().any(|c| c.contains("nrm current")));
    }
}
