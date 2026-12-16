//! Python 版本工具专项流程：可选安装 uv 或 pyenv，国内镜像优先，支持切版本与切源。
//!
//! 设计要点：
//! - uv（Rust 编写，全平台）用 UV_DEFAULT_INDEX 切 PyPI 源，用 UV_PYTHON_INSTALL_MIRROR
//!   （同步写入 uv.toml 的 python-install-mirror）切 CPython 解释器镜像；解释器在 GitHub release，
//!   华为/清华/中科大/阿里的 github-release 路径实测未同步（返回 HTML），统一走 npmmirror；
//! - pyenv（仅 macOS/Linux）用 PYTHON_BUILD_MIRROR_URL + SKIP_CHECKSUM 按路径替换切源码下载镜像，避免从 python.org 龟速下载；
//! - uv 只提供 CPython 3.8+ 预构建包，3.5/3.6/3.7 等旧版本自动回退到 pyenv 源码构建；
//! - 两个工具本体都用官方地址 + 国内加速代理依次尝试；
//! - devkit 自己管理 shell 配置块与 uv.toml（带标记），切源时幂等替换，卸载时可精确清理；
//! - 严格按用户主动选择执行：版本工具、下载源、安装方式都必选，首次访问无默认值；
//! - 项目级自动切换：uv 用 uv.lock（uv sync），pyenv 用 .python-version。

use crate::manager::PackageManager;
use crate::utils::{self, is_dry_run};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// GitHub 加速代理，顺序尝试；首个成功即返回。
const GH_PROXIES: [&str; 3] = [
    "https://gh-proxy.com/",
    "https://ghproxy.net/",
    "https://ghfast.top/",
];

/// uv 的 CPython 解释器镜像（python-build-standalone release）。
/// 华为云/清华/中科大/阿里的 github-release 路径实测均返回 HTML 首页（未同步），
/// 只有 npmmirror 的 binary 镜像真正可用（实测 cpython-3.8.19 1.71s 装完）。
/// 该地址作为 UV_PYTHON_INSTALL_MIRROR / uv.toml python-install-mirror 的值。
const CPYTHON_MIRROR_CN: &str = "https://registry.npmmirror.com/-/binary/python-build-standalone";

/// 所选 pyenv 源码镜像缺某个历史版本时的国内兜底（按实测可用性排序）。
/// 清华的 /python 路径对老版本返回 403，因此不放进兜底链。
const PYTHON_SOURCE_FALLBACKS: [&str; 3] = [
    "https://repo.huaweicloud.com/python",
    "https://registry.npmmirror.com/-/binary/python",
    "https://mirrors.ustc.edu.cn/python",
];

/// GNU 源码（readline 等）的国内镜像；ftpmirror.gnu.org 国内常超时。
const GNU_MIRRORS: [&str; 3] = [
    "https://repo.huaweicloud.com/gnu",
    "https://mirrors.aliyun.com/gnu",
    "https://mirrors.tuna.tsinghua.edu.cn/gnu",
];

/// PyPI 旧版 `/packages/source/...` 路径的国内镜像；只有华为云仓库保留了这段布局。
const PYPI_MIRRORS: [&str; 2] = [
    "https://repo.huaweicloud.com/repository/pypi",
    "https://mirrors.aliyun.com/pypi",
];

/// 提供 simple 索引的国内 PyPI 镜像；老包只保留带哈希的新版路径，必须查索引才能拿到真实地址。
const PYPI_INDEX_BASES: [&str; 2] = [
    "https://mirrors.aliyun.com/pypi",
    "https://repo.huaweicloud.com/repository/pypi",
];

const UV_INSTALLER: &str = "https://astral.sh/uv/install.sh";
const UV_INSTALLER_PS: &str = "https://astral.sh/uv/install.ps1";
const PYENV_INSTALLER: &str =
    "https://raw.githubusercontent.com/pyenv/pyenv-installer/master/bin/pyenv-installer";

/// 一个下载源同时决定：PyPI 包索引、uv 的 CPython 解释器镜像、pyenv 的源码下载镜像。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PythonMirror {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    /// PyPI 包索引（UV_DEFAULT_INDEX / uv.toml [[index]]）。
    pub pypi_index: &'static str,
    /// uv 的 CPython 解释器下载镜像（uv.toml python-install-mirror）。
    pub cpython_mirror: &'static str,
    /// pyenv 的 Python 源码下载镜像（PYTHON_BUILD_MIRROR_URL）。
    pub pyenv_mirror: &'static str,
    pub recommended: bool,
}

pub const MIRRORS: [PythonMirror; 5] = [
    PythonMirror {
        id: "huawei",
        label: "华为云镜像",
        description: "华为云 PyPI；CPython 解释器走 npmmirror（唯一实测可用的 python-build-standalone 镜像）",
        pypi_index: "https://repo.huaweicloud.com/repository/pypi/simple",
        cpython_mirror: CPYTHON_MIRROR_CN,
        pyenv_mirror: "https://repo.huaweicloud.com/python/",
        recommended: true,
    },
    PythonMirror {
        id: "tsinghua",
        label: "清华 TUNA 镜像",
        description: "PyPI 走清华源；CPython 解释器走 npmmirror；可点「检测源」确认",
        pypi_index: "https://pypi.tuna.tsinghua.edu.cn/simple",
        cpython_mirror: CPYTHON_MIRROR_CN,
        pyenv_mirror: "https://mirrors.tuna.tsinghua.edu.cn/python/",
        recommended: false,
    },
    PythonMirror {
        id: "aliyun",
        label: "阿里云镜像",
        description: "PyPI 走阿里云源；CPython 解释器走 npmmirror；适合企业网络",
        pypi_index: "https://mirrors.aliyun.com/pypi/simple/",
        cpython_mirror: CPYTHON_MIRROR_CN,
        pyenv_mirror: "https://mirrors.aliyun.com/python/",
        recommended: false,
    },
    PythonMirror {
        id: "ustc",
        label: "中科大镜像",
        description: "PyPI 走 USTC 源；CPython 解释器走 npmmirror；Python 源码走 USTC",
        pypi_index: "https://mirrors.ustc.edu.cn/pypi/simple",
        cpython_mirror: CPYTHON_MIRROR_CN,
        pyenv_mirror: "https://mirrors.ustc.edu.cn/python/",
        recommended: false,
    },
    PythonMirror {
        id: "official",
        label: "官方源（海外）",
        description: "pypi.org + GitHub 官方 release；适合可直连海外的网络",
        pypi_index: "https://pypi.org/simple",
        cpython_mirror: "https://github.com/astral-sh/python-build-standalone/releases/download/",
        pyenv_mirror: "https://www.python.org/ftp/python/",
        recommended: false,
    },
];

pub fn mirror(id: &str) -> Option<PythonMirror> {
    MIRRORS.iter().copied().find(|item| item.id == id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PythonManager {
    /// 不使用版本工具，直接用包管理器安装官方 Python。
    Direct,
    /// Rust 编写的下一代全能工具，替代 pip/venv/pyenv/pip-tools，全平台。
    Uv,
    /// 成熟的版本管理工具，仅 macOS / Linux（Windows 请用 pyenv-win 或 uv）。
    Pyenv,
}

impl PythonManager {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "direct" => Some(Self::Direct),
            "uv" => Some(Self::Uv),
            "pyenv" => Some(Self::Pyenv),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Uv => "uv",
            Self::Pyenv => "pyenv",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Direct => "不安装（仅官方 Python）",
            Self::Uv => "uv",
            Self::Pyenv => "pyenv",
        }
    }

    pub fn supported(self) -> bool {
        match self {
            // pyenv 的 Unix shell 脚本原生不支持 Windows（Windows 有另一套 pyenv-win）。
            Self::Pyenv => !cfg!(target_os = "windows"),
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
pub struct PythonPlan {
    pub manager: String,
    pub version_manager: String,
    /// Python 版本，如 3.12 / 3.11。
    pub python_version: String,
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
pub struct PythonRequest {
    #[serde(flatten)]
    pub plan: PythonPlan,
    #[serde(default)]
    pub dry_run: bool,
}

impl PythonPlan {
    fn overseas(&self) -> bool {
        utils::is_overseas(self.network.as_deref())
    }

    fn version_manager(&self) -> Result<PythonManager> {
        PythonManager::parse(&self.version_manager)
            .ok_or_else(|| anyhow::anyhow!("未知的版本工具：{}", self.version_manager))
    }

    fn mirror(&self) -> Result<PythonMirror> {
        let id = self
            .mirror
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("请先主动选择 Python 下载源"))?;
        mirror(id).ok_or_else(|| anyhow::anyhow!("未知的 Python 下载源：{id}"))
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
    pub pypi_index: &'static str,
    pub cpython_mirror: &'static str,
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
    pub direct_python_installed: bool,
    pub uv_installed: bool,
    pub pyenv_installed: bool,
    pub current_python: String,
}

pub fn uv_binary_path() -> Option<PathBuf> {
    utils::home_dir().ok().map(|home| {
        #[cfg(target_os = "windows")]
        {
            home.join(".local").join("bin").join("uv.exe")
        }
        #[cfg(not(target_os = "windows"))]
        {
            home.join(".local").join("bin").join("uv")
        }
    })
}

pub fn pyenv_dir() -> Option<PathBuf> {
    utils::home_dir().ok().map(|home| home.join(".pyenv"))
}

fn uv_installed() -> bool {
    utils::command_exists("uv") || uv_binary_path().is_some_and(|path| path.is_file())
}

fn pyenv_installed() -> bool {
    pyenv_dir().is_some_and(|dir| dir.join("bin").join("pyenv").is_file())
}

fn current_python_version() -> String {
    for program in ["python3", "python"] {
        if let Ok(output) = std::process::Command::new(program)
            .arg("--version")
            .output()
            && output.status.success()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            let combined = format!("{}{}", text, String::from_utf8_lossy(&output.stderr));
            return combined.trim().to_string();
        }
    }
    String::new()
}

pub fn status_info() -> StatusInfo {
    let uv_on = uv_installed();
    let pyenv_on = pyenv_installed();
    StatusInfo {
        managers: vec![
            ManagerOption {
                id: PythonManager::Direct.id(),
                label: PythonManager::Direct.label(),
                description: "直接用所选包管理器安装官方 CPython，不引入版本工具",
                installed: utils::command_exists("python3") || utils::command_exists("python"),
                supported: true,
                recommended: false,
            },
            ManagerOption {
                id: PythonManager::Uv.id(),
                label: PythonManager::Uv.label(),
                description: "Rust 编写的下一代全能工具，极速替代 pip/venv/pyenv；uv.lock 支持项目级依赖锁定；全平台",
                installed: uv_on,
                supported: true,
                recommended: true,
            },
            ManagerOption {
                id: PythonManager::Pyenv.id(),
                label: PythonManager::Pyenv.label(),
                description: "成熟的 Python 版本管理工具，.python-version 支持项目级切换；仅 macOS / Linux",
                installed: pyenv_on,
                supported: PythonManager::Pyenv.supported(),
                recommended: false,
            },
        ],
        mirrors: MIRRORS
            .iter()
            .map(|item| MirrorOption {
                id: item.id,
                label: item.label,
                description: item.description,
                pypi_index: item.pypi_index,
                cpython_mirror: item.cpython_mirror,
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
                description: "直接从 astral.sh / GitHub 下载安装脚本，适合可直连海外的网络",
                recommended: false,
            },
        ],
        direct_python_installed: utils::command_exists("python3")
            || utils::command_exists("python"),
        uv_installed: uv_on,
        pyenv_installed: pyenv_on,
        current_python: current_python_version(),
    }
}

/// 校验并规范化 Python 版本：形如 3.12 / 3.11.9。
fn normalize_version(input: &str) -> Result<String> {
    let value = input.trim();
    let parts: Vec<&str> = value.split('.').collect();
    if parts.is_empty()
        || parts.len() > 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
    {
        bail!("Python 版本格式无效：{input}，示例：3.12 或 3.11.9");
    }
    Ok(parts.join("."))
}

/// uv 的 CPython 来自 python-build-standalone 预构建包，macOS x86_64 最低只到 3.8；
/// 3.7 及更早版本会报 `No download found for request: cpython-3.5-macos-x86_64-none`。
fn uv_supports_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    let major = parts.first().and_then(|value| value.parse::<u64>().ok());
    let minor = parts.get(1).and_then(|value| value.parse::<u64>().ok());
    matches!((major, minor), (Some(major), Some(minor)) if major > 3 || (major == 3 && minor >= 8))
}

/// 用户选了 uv 但版本低于 3.8 时，自动回退到 pyenv 源码构建，并在预览中提示。
fn uv_fallback_needed(request: &PythonRequest) -> Result<bool> {
    let manager = request.plan.version_manager()?;
    if manager != PythonManager::Uv {
        return Ok(false);
    }
    let version = normalize_version(&request.plan.python_version)?;
    Ok(!uv_supports_version(&version))
}

/// pyenv 的 `PYTHON_BUILD_MIRROR_URL` 默认是「校验和目录」模式，直接传 python.org
/// 路径结构会 404 并回落到官方源。加 `SKIP_CHECKSUM` 后按 URL 路径替换，镜像才真正生效。
fn pyenv_mirror_envs(mirror: PythonMirror) -> [(&'static str, &'static str); 2] {
    [
        (
            "PYTHON_BUILD_MIRROR_URL",
            mirror.pyenv_mirror.trim_end_matches('/'),
        ),
        ("PYTHON_BUILD_MIRROR_URL_SKIP_CHECKSUM", "1"),
    ]
}

/// python-build 定义里引用的源码包。
#[derive(Debug, Clone, PartialEq, Eq)]
struct PyenvSourcePackage {
    filename: String,
    original_url: String,
    checksum: String,
}

/// 读取指定版本（含同系列补丁版本）定义里引用的 OpenSSL 源码包。
///
/// `PYTHON_BUILD_MIRROR_URL` 只替换 python.org 的地址，OpenSSL 等第三方依赖仍会直连
/// `www.openssl.org`；该域名现在 301 到 GitHub release，国内常出现 HTTP2 / SSL 错误，
/// 因此需要提前把这些包下载到 python-build 缓存目录。
fn pyenv_openssl_packages(version: &str) -> Result<Vec<PyenvSourcePackage>> {
    let dir = utils::home_dir()?
        .join(".pyenv")
        .join("plugins")
        .join("python-build")
        .join("share")
        .join("python-build");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let prefix = format!("{version}.");
    let mut packages: Vec<PyenvSourcePackage> = Vec::new();
    for entry in fs::read_dir(&dir)
        .with_context(|| format!("读取 python-build 定义目录 {} 失败", dir.display()))?
    {
        let path = entry?.path();
        if !path.is_file() {
            continue;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name != version && !name.starts_with(&prefix) {
            continue;
        }
        let text = fs::read_to_string(&path)
            .with_context(|| format!("读取 python-build 定义 {} 失败", path.display()))?;
        for line in text.lines() {
            if !line.contains("https://www.openssl.org/") {
                continue;
            }
            let Some(start) = line.find("\"https://www.openssl.org/") else {
                continue;
            };
            let rest = &line[start + 1..];
            let Some(end) = rest.find('"') else {
                continue;
            };
            let Some((url, checksum)) = rest[..end].split_once('#') else {
                continue;
            };
            let Some(filename) = url.rsplit('/').next() else {
                continue;
            };
            if filename.is_empty() || checksum.is_empty() {
                continue;
            }
            let package = PyenvSourcePackage {
                filename: filename.to_string(),
                original_url: url.to_string(),
                checksum: checksum.to_ascii_lowercase(),
            };
            if !packages.contains(&package) {
                packages.push(package);
            }
        }
    }
    Ok(packages)
}

/// pyenv 会把 `3.2` 这类大版本解析为同系列最新补丁版本（如 `3.2.6`）。
/// 这里按定义文件名还原同样的选择，避免预下载整个系列的所有源码包。
fn resolve_pyenv_definition_version(version: &str) -> Result<String> {
    let dir = utils::home_dir()?
        .join(".pyenv")
        .join("plugins")
        .join("python-build")
        .join("share")
        .join("python-build");
    if dir.join(version).is_file() {
        return Ok(version.to_string());
    }
    let prefix = format!("{version}.");
    let mut best: Option<(Vec<u64>, String)> = None;
    if !dir.is_dir() {
        return Ok(version.to_string());
    }
    for entry in fs::read_dir(&dir)
        .with_context(|| format!("读取 python-build 定义目录 {} 失败", dir.display()))?
    {
        let path = entry?.path();
        if !path.is_file() {
            continue;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if !name.starts_with(&prefix) {
            continue;
        }
        let key: Vec<u64> = name
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect();
        if best.as_ref().is_none_or(|(best_key, _)| key > *best_key) {
            best = Some((key, name.to_string()));
        }
    }
    Ok(best
        .map(|(_, name)| name)
        .unwrap_or_else(|| version.to_string()))
}

/// 读取目标版本定义里引用的全部源码包（任意 https 地址 + SHA256）。
///
/// 旧版 CPython 的定义除了 python.org 源码，还会引用 readline（GNU）、setuptools / pip
/// （PyPI 旧版路径）与 OpenSSL，这些地址都不受 `PYTHON_BUILD_MIRROR_URL` 影响，
/// 必须由 devkit 提前按国内镜像预下载到缓存，否则编译到最后一步才失败。
fn pyenv_definition_packages(version: &str) -> Result<Vec<PyenvSourcePackage>> {
    let resolved = resolve_pyenv_definition_version(version)?;
    let path = utils::home_dir()?
        .join(".pyenv")
        .join("plugins")
        .join("python-build")
        .join("share")
        .join("python-build")
        .join(&resolved);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(&path)
        .with_context(|| format!("读取 python-build 定义 {} 失败", path.display()))?;
    let mut packages = Vec::new();
    for line in text.lines() {
        let Some(start) = line.find("\"https://") else {
            continue;
        };
        let rest = &line[start + 1..];
        let Some(end) = rest.find('"') else {
            continue;
        };
        let Some((url, checksum)) = rest[..end].split_once('#') else {
            continue;
        };
        // 只处理 SHA256（64 位十六进制），其它校验格式交给 python-build 自己下载。
        if checksum.len() != 64 || !checksum.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            continue;
        }
        let Some(filename) = url.rsplit('/').next() else {
            continue;
        };
        if filename.is_empty() {
            continue;
        }
        let package = PyenvSourcePackage {
            filename: filename.to_string(),
            original_url: url.to_string(),
            checksum: checksum.to_ascii_lowercase(),
        };
        if !packages.contains(&package) {
            packages.push(package);
        }
    }
    Ok(packages)
}

/// 按包地址所属站点给出国内候选地址：所选镜像优先，最后回退官方地址。
fn package_source_urls(
    package: &PyenvSourcePackage,
    mirror: PythonMirror,
    overseas: bool,
) -> Vec<String> {
    let url = package.original_url.as_str();
    if overseas {
        return vec![url.to_string()];
    }

    // CPython 源码：所选镜像 → 国内兜底 → 官方。
    if url.starts_with("https://www.python.org/ftp/python/") {
        return python_source_urls(url, mirror, overseas);
    }

    // OpenSSL 旧地址已 301 到 GitHub release，走 gh 代理。
    if url.contains("openssl.org/") {
        if let Some(release) = openssl_release_url(url) {
            let mut urls = proxy_urls(&release, overseas);
            if urls.len() > 1 {
                // 实测 gh-proxy.com 下载 OpenSSL release 最快，ghfast.top 常在 2~3MB 后超时。
                urls.swap(0, 1);
            }
            urls.push(url.to_string());
            return urls;
        }
        return vec![url.to_string()];
    }

    // GNU 源码（readline 等）。
    for prefix in [
        "https://ftpmirror.gnu.org/",
        "https://ftp.gnu.org/gnu/",
        "http://ftp.gnu.org/gnu/",
    ] {
        if let Some(suffix) = url.strip_prefix(prefix) {
            let mut urls: Vec<String> = GNU_MIRRORS
                .iter()
                .map(|base| format!("{base}/{suffix}"))
                .collect();
            urls.push(url.to_string());
            return urls;
        }
    }

    // PyPI 旧版 `/packages/source/...` 路径（setuptools / pip）。
    for prefix in [
        "https://pypi.python.org/",
        "https://pypi.org/",
        "https://files.pythonhosted.org/",
    ] {
        if let Some(suffix) = url.strip_prefix(prefix) {
            let mut urls: Vec<String> = PYPI_MIRRORS
                .iter()
                .map(|base| format!("{base}/{suffix}"))
                .collect();
            urls.push(url.to_string());
            return urls;
        }
    }

    // 其它 GitHub 地址同样走 gh 代理。
    if url.starts_with("https://github.com/") {
        let mut urls = proxy_urls(url, overseas);
        urls.push(url.to_string());
        return urls;
    }

    vec![url.to_string()]
}

/// 把 simple 索引里的相对 href 解析成绝对地址（索引页常给出 `../../packages/...`）。
fn resolve_relative(base: &str, href: &str) -> Option<String> {
    let href = href.split('#').next().unwrap_or(href).trim();
    if href.is_empty() {
        return None;
    }
    if href.starts_with("http://") || href.starts_with("https://") {
        return Some(href.to_string());
    }
    let scheme_end = base.find("://")? + 3;
    let rest = &base[scheme_end..];
    let slash = rest.find('/')?;
    let origin = &base[..scheme_end + slash];
    let mut segments: Vec<&str> = rest[slash..].trim_end_matches('/').split('/').collect();
    for part in href.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if segments.len() > 1 {
                    segments.pop();
                }
            }
            other => segments.push(other),
        }
    }
    Some(format!("{origin}{}", segments.join("/")))
}

/// 在 simple 索引 HTML 里找到指定文件名对应的 href。
fn find_href(html: &str, filename: &str) -> Option<String> {
    let mut rest = html;
    while let Some(start) = rest.find("href=\"") {
        let tail = &rest[start + 6..];
        let end = tail.find('"')?;
        let value = &tail[..end];
        if value.contains(filename) {
            return Some(value.to_string());
        }
        rest = &tail[end..];
    }
    None
}

/// 从国内 PyPI 镜像的 simple 索引解析某个文件的真实下载地址。
///
/// 旧版 CPython 的 setuptools / pip 走的是 `/packages/source/...` 旧路径，多数镜像已不再
/// 提供（404），必须查索引拿到带哈希的新路径。失败时返回空，交由调用方回退旧路径与官方地址。
fn resolve_pypi_urls(original_url: &str, filename: &str) -> Vec<String> {
    let Some(index) = original_url.find("/packages/source/") else {
        return Vec::new();
    };
    let rest = &original_url[index + "/packages/source/".len()..];
    let mut parts = rest.split('/');
    let _letter = parts.next();
    let Some(package) = parts.next() else {
        return Vec::new();
    };
    if package.is_empty() || !filename.starts_with(package) {
        return Vec::new();
    }

    let mut urls = Vec::new();
    for base in PYPI_INDEX_BASES {
        let index_url = format!("{base}/simple/{package}/");
        let temporary = utils::temp_path(&format!("devkit-pypi-index-{package}.html"));
        if utils::download_file(&index_url, &temporary).is_err() {
            continue;
        }
        let html = fs::read_to_string(&temporary).unwrap_or_default();
        let _ = fs::remove_file(&temporary);
        if let Some(url) = find_href(&html, filename)
            .and_then(|href| resolve_relative(&index_url, &href))
            .filter(|url| !urls.contains(url))
        {
            urls.push(url);
        }
    }
    urls
}

/// 预下载 python-build 定义里引用的全部源码包到缓存目录。
///
/// 部分国内镜像没有同步很老的历史版本（例如阿里云缺 Python 3.2.6），直接让
/// python-build 请求会 404；readline / setuptools / pip 更是完全不走镜像。
/// 这里按「所选镜像 → 国内兜底 → 官方」依次尝试并校验 SHA256，成功后
/// python-build 的 `reuse_existing_tarball` 会直接复用缓存，不再联网。
fn prefetch_pyenv_sources(
    version: &str,
    mirror: PythonMirror,
    overseas: bool,
    cache: &Path,
) -> Result<()> {
    let packages = pyenv_definition_packages(version)?;
    if packages.is_empty() {
        return Ok(());
    }
    if !is_dry_run() {
        fs::create_dir_all(cache)
            .with_context(|| format!("创建 python-build 缓存目录 {} 失败", cache.display()))?;
    }
    for package in packages {
        let destination = cache.join(&package.filename);
        if destination.is_file()
            && sha256_file(&destination).as_deref() == Some(package.checksum.as_str())
        {
            utils::info(&format!(
                "python-build 缓存已就绪：{}",
                destination.display()
            ));
            continue;
        }
        if is_dry_run() {
            utils::info(&format!(
                "[dry-run] 将预下载 {} 到 {}",
                package.filename,
                cache.display()
            ));
            continue;
        }
        utils::step(&format!(
            "预下载 python-build 依赖 {}（所选镜像缺失时自动切换国内兜底）",
            package.filename
        ));
        let temporary = utils::temp_path(&package.filename);
        let mut urls = package_source_urls(&package, mirror, overseas);
        if !overseas && package.original_url.contains("/packages/source/") {
            // 旧版 PyPI 路径多数镜像已 404，先用 simple 索引解析出的真实地址。
            let mut resolved = resolve_pypi_urls(&package.original_url, &package.filename);
            resolved.extend(urls);
            urls = resolved;
        }
        let used = utils::download_file_with_fallback(&urls, &temporary)?;
        let actual = sha256_file(&temporary).unwrap_or_default();
        if actual != package.checksum {
            let _ = fs::remove_file(&temporary);
            bail!(
                "{} 校验失败：期望 {}，实际 {}（下载通道 {}）",
                package.filename,
                package.checksum,
                actual,
                used
            );
        }
        fs::copy(&temporary, &destination)
            .with_context(|| format!("写入 python-build 缓存 {} 失败", destination.display()))?;
        let _ = fs::remove_file(&temporary);
        utils::success(&format!(
            "已缓存 {}（下载通道 {}）",
            destination.display(),
            used
        ));
    }
    Ok(())
}

/// 生成 CPython 源码包下载地址：所选镜像优先，缺失该历史版本时依次尝试国内兜底。
fn python_source_urls(original_url: &str, mirror: PythonMirror, overseas: bool) -> Vec<String> {
    if overseas {
        return vec![original_url.to_string()];
    }
    let Some(suffix) = original_url.strip_prefix("https://www.python.org/ftp/python/") else {
        return vec![original_url.to_string()];
    };
    let mut bases = vec![mirror.pyenv_mirror.trim_end_matches('/').to_string()];
    for fallback in PYTHON_SOURCE_FALLBACKS {
        if !bases.iter().any(|base| base == fallback) {
            bases.push(fallback.to_string());
        }
    }
    let mut urls: Vec<String> = bases
        .into_iter()
        .map(|base| format!("{base}/{suffix}"))
        .collect();
    urls.push(original_url.to_string());
    urls
}

/// 把 openssl.org 的旧地址映射到 GitHub release 资源地址。
fn openssl_release_url(original_url: &str) -> Option<String> {
    let filename = original_url.rsplit('/').next()?;
    let version = filename.strip_prefix("openssl-")?.strip_suffix(".tar.gz")?;
    let tag = format!("OpenSSL_{}", version.replace('.', "_"));
    Some(format!(
        "https://github.com/openssl/openssl/releases/download/{tag}/{filename}"
    ))
}

fn sha256_file(path: &Path) -> Option<String> {
    for (program, args) in [("shasum", vec!["-a", "256"]), ("sha256sum", Vec::new())] {
        let mut command = std::process::Command::new(program);
        command.args(args);
        command.arg(path);
        let Ok(output) = command.output() else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        if let Some(value) = text.split_whitespace().next() {
            return Some(value.to_ascii_lowercase());
        }
    }
    None
}

/// 预下载 python-build 需要的 OpenSSL 源码包到 `~/.pyenv/cache`。
///
/// python-build 会优先复用缓存并校验 SHA256；这样旧版 CPython（如 3.2）不再直连
/// `www.openssl.org`（现 301 到 GitHub，国内常失败），而是走 gh 代理下载。
fn prefetch_pyenv_openssl(version: &str, overseas: bool) -> Result<PathBuf> {
    let cache = utils::home_dir()?.join(".pyenv").join("cache");
    let packages = pyenv_openssl_packages(version)?;
    if packages.is_empty() {
        return Ok(cache);
    }
    if !is_dry_run() {
        fs::create_dir_all(&cache)
            .with_context(|| format!("创建 python-build 缓存目录 {} 失败", cache.display()))?;
    }
    for package in packages {
        let destination = cache.join(&package.filename);
        if destination.is_file()
            && sha256_file(&destination).as_deref() == Some(package.checksum.as_str())
        {
            utils::info(&format!(
                "python-build 缓存已就绪：{}",
                destination.display()
            ));
            continue;
        }
        let Some(release_url) = openssl_release_url(&package.original_url) else {
            utils::warn(&format!(
                "无法映射 OpenSSL 下载地址，跳过预下载：{}",
                package.original_url
            ));
            continue;
        };
        if is_dry_run() {
            utils::info(&format!(
                "[dry-run] 将预下载 {} 到 {}",
                package.filename,
                cache.display()
            ));
            continue;
        }
        utils::step(&format!(
            "预下载 python-build 依赖 {}（校验和 {}）",
            package.filename, package.checksum
        ));
        let temporary = utils::temp_path(&package.filename);
        let mut urls = proxy_urls(&release_url, overseas);
        if !overseas && urls.len() > 1 {
            // 实测 gh-proxy.com 下载 OpenSSL release 最快，ghfast.top 常在 2~3MB 后超时。
            urls.swap(0, 1);
        }
        let used = utils::download_file_with_fallback(&urls, &temporary)?;
        let actual = sha256_file(&temporary).unwrap_or_default();
        if actual != package.checksum {
            let _ = fs::remove_file(&temporary);
            bail!(
                "{} 校验失败：期望 {}，实际 {}（下载通道 {}）",
                package.filename,
                package.checksum,
                actual,
                used
            );
        }
        fs::copy(&temporary, &destination)
            .with_context(|| format!("写入 python-build 缓存 {} 失败", destination.display()))?;
        let _ = fs::remove_file(&temporary);
        utils::success(&format!(
            "已缓存 {}（下载通道 {}）",
            destination.display(),
            used
        ));
    }
    Ok(cache)
}

/// 校验请求并返回解析后的版本工具、下载源、安装方式与规范化版本。
pub fn validate(
    request: &PythonRequest,
) -> Result<(PythonManager, PythonMirror, InstallMethod, String)> {
    let manager = PackageManager::parse_id(&request.plan.manager)
        .with_context(|| format!("未知的包管理器：{}", request.plan.manager))?;
    let valid = (manager.is_macos() && cfg!(target_os = "macos"))
        || (manager.is_windows() && cfg!(target_os = "windows"));
    if !valid {
        bail!("包管理器 {} 不适用于当前系统", manager.label());
    }

    let requested_manager = request.plan.version_manager()?;
    if !requested_manager.supported() {
        bail!(
            "版本工具 {} 不支持当前系统（Windows 请使用 uv）",
            requested_manager.label()
        );
    }
    let mirror = request.plan.mirror()?;
    let install_method = request.plan.install_method();
    let version = normalize_version(&request.plan.python_version)?;
    let version_manager = if uv_fallback_needed(request)? {
        if !PythonManager::Pyenv.supported() {
            bail!(
                "uv 仅提供 CPython 3.8 及以上的预构建包；{} 无可用预构建，Windows 也没有 pyenv 回退，请改用 3.8+ 版本",
                version
            );
        }
        PythonManager::Pyenv
    } else {
        requested_manager
    };
    Ok((version_manager, mirror, install_method, version))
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
fn block_marker(manager: PythonManager) -> (&'static str, &'static str) {
    match manager {
        PythonManager::Direct => ("# >>> devkit python env >>>", "# <<< devkit python env <<<"),
        PythonManager::Uv => ("# >>> devkit python uv >>>", "# <<< devkit python uv <<<"),
        PythonManager::Pyenv => (
            "# >>> devkit python pyenv >>>",
            "# <<< devkit python pyenv <<<",
        ),
    }
}

fn shell_block(manager: PythonManager, mirror: PythonMirror) -> Vec<String> {
    let (start, end) = block_marker(manager);
    let mut lines = vec![start.to_string()];
    match manager {
        PythonManager::Direct => {
            lines.push("# CPython 由包管理器安装，虚拟环境建议用 python3 -m venv".to_string());
        }
        PythonManager::Uv => {
            #[cfg(not(target_os = "windows"))]
            {
                lines.push("export UV_DEFAULT_INDEX=\"__PYPI__\"".to_string());
                lines.push("export PATH=\"$HOME/.local/bin:$PATH\"".to_string());
            }
            #[cfg(target_os = "windows")]
            {
                lines.push("$env:UV_DEFAULT_INDEX=\"__PYPI__\"".to_string());
                lines.push("$env:Path=\"$env:USERPROFILE\\.local\\bin;$env:Path\"".to_string());
            }
        }
        PythonManager::Pyenv => {
            #[cfg(not(target_os = "windows"))]
            {
                lines.push("export PYENV_ROOT=\"$HOME/.pyenv\"".to_string());
                lines.push("export PATH=\"$PYENV_ROOT/bin:$PATH\"".to_string());
                lines.push(format!(
                    "export PYTHON_BUILD_MIRROR_URL=\"{}\"",
                    mirror.pyenv_mirror.trim_end_matches('/')
                ));
                lines.push("export PYTHON_BUILD_MIRROR_URL_SKIP_CHECKSUM=1".to_string());
                lines.push("eval \"$(pyenv init -)\"".to_string());
            }
            #[cfg(target_os = "windows")]
            {
                lines.push("# pyenv 原生版不支持 Windows，请使用 uv".to_string());
            }
        }
    }
    // 将占位符替换为实际 PyPI 源，避免为不同平台重复整段定义。
    let pypi = mirror.pypi_index;
    let rendered: Vec<String> = lines
        .iter()
        .map(|line| line.replace("__PYPI__", pypi))
        .collect();
    let mut result = vec![start.to_string()];
    result.extend(rendered.into_iter().skip(1));
    result.push(end.to_string());
    result
}

/// 把 devkit 管理的 shell 块写入配置；只替换对应工具的块，不动用户其它配置。
fn configure_shell(manager: PythonManager, mirror: PythonMirror) -> Result<()> {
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

/// 幂等写入 ~/.config/uv/uv.toml：PyPI 索引 + CPython 解释器镜像。
/// 该文件的两个键都由 devkit 按用户所选源整体重写，避免残留上一次的镜像。
fn write_uv_config(mirror: PythonMirror) -> Result<()> {
    let home = utils::home_dir()?;
    let dir = home.join(".config").join("uv");
    let file = dir.join("uv.toml");
    let lines = vec![
        "# devkit 管理的国内镜像配置".to_string(),
        format!("python-install-mirror = \"{}\"", mirror.cpython_mirror),
        String::new(),
        "[[index]]".to_string(),
        format!("url = \"{}\"", mirror.pypi_index),
        "default = true".to_string(),
    ];
    let content = format!("{}\n", lines.join("\n"));

    if is_dry_run() {
        utils::info(&format!("[dry-run] 将写入 {}：", file.display()));
        for line in &lines {
            utils::info(&format!("    {line}"));
        }
        return Ok(());
    }
    fs::create_dir_all(&dir)?;
    fs::write(&file, content).with_context(|| format!("无法写入 {}", file.display()))?;
    utils::success(&format!("已写入 {}", file.display()));
    Ok(())
}

fn install_uv(mirror: PythonMirror, method: InstallMethod, overseas: bool) -> Result<()> {
    if uv_installed() {
        utils::info("uv 已安装，跳过工具安装");
    } else {
        utils::step(&format!(
            "安装 uv（方式：{}）",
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
            let script = utils::temp_path("uv-install.ps1");
            let urls = if overseas {
                vec![UV_INSTALLER_PS.to_string()]
            } else if method == InstallMethod::Proxy {
                proxy_urls(UV_INSTALLER_PS, false)
            } else {
                vec![UV_INSTALLER_PS.to_string()]
            };
            let used = utils::download_file_with_fallback(&urls, &script)?;
            utils::info(&format!("uv 安装脚本下载通道：{used}"));
            let script_path = script.to_string_lossy().to_string();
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
            let script = utils::temp_path("uv-install.sh");
            let urls = if overseas {
                vec![UV_INSTALLER.to_string()]
            } else if method == InstallMethod::Proxy {
                proxy_urls(UV_INSTALLER, false)
            } else {
                vec![UV_INSTALLER.to_string()]
            };
            let used = utils::download_file_with_fallback(&urls, &script)?;
            utils::info(&format!("uv 安装脚本下载通道：{used}"));
            let script_path = script.to_string_lossy().to_string();
            utils::run_command("/bin/sh", &[script_path.as_str()])?;
        }
    }
    write_uv_config(mirror)?;
    configure_shell(PythonManager::Uv, mirror)?;
    Ok(())
}

/// pyenv-installer 遇到残缺的 ~/.pyenv（只有 shims/versions 空目录，没有 bin/pyenv）会直接
/// 报 "Kindly remove ... first" 并退出。这里先把它改名备份，不删除任何用户数据。
fn recover_broken_pyenv_dir(dir: &Path) -> Result<()> {
    if !dir.exists() || dir.join("bin").join("pyenv").is_file() {
        return Ok(());
    }
    if is_dry_run() {
        utils::warn(&format!(
            "[dry-run] 检测到残缺的 pyenv 目录 {}，真实执行时会先备份再重装",
            dir.display()
        ));
        return Ok(());
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0);
    let backup = dir.with_file_name(format!(".pyenv.devkit-backup-{stamp}"));
    fs::rename(dir, &backup)
        .with_context(|| format!("无法备份残缺的 pyenv 目录 {} → {}", dir.display(), backup.display()))?;
    utils::warn(&format!(
        "检测到残缺的 pyenv 目录 {}，已备份为 {} 后重新安装（未删除任何文件）",
        dir.display(),
        backup.display()
    ));
    Ok(())
}

fn recover_broken_pyenv_root() -> Result<()> {
    let Some(dir) = pyenv_dir() else {
        return Ok(());
    };
    recover_broken_pyenv_dir(&dir)
}

fn install_pyenv(mirror: PythonMirror, method: InstallMethod, overseas: bool) -> Result<()> {
    if pyenv_installed() {
        utils::info("pyenv 已安装，跳过工具安装");
        return Ok(());
    }
    recover_broken_pyenv_root()?;
    if cfg!(target_os = "windows") {
        bail!("pyenv 原生版不支持 Windows，请使用 uv");
    }
    utils::step(&format!(
        "安装 pyenv（方式：{}）",
        if overseas {
            "海外官方直连"
        } else {
            match method {
                InstallMethod::Proxy => "国内代理加速",
                InstallMethod::Direct => "官方地址直连",
            }
        }
    ));
    let script = utils::temp_path("pyenv-install.sh");
    let urls = if overseas {
        vec![PYENV_INSTALLER.to_string()]
    } else if method == InstallMethod::Proxy {
        proxy_urls(PYENV_INSTALLER, false)
    } else {
        vec![PYENV_INSTALLER.to_string()]
    };
    let used = utils::download_file_with_fallback(&urls, &script)?;
    utils::info(&format!("pyenv 安装脚本下载通道：{used}"));
    let script_path = script.to_string_lossy().to_string();
    utils::run_command("/bin/bash", &[script_path.as_str()])?;
    configure_shell(PythonManager::Pyenv, mirror)?;
    Ok(())
}

fn install_python_with_uv(version: &str, mirror: PythonMirror) -> Result<()> {
    utils::step(&format!(
        "安装 CPython {version}（uv，镜像 {}）",
        mirror.label
    ));
    utils::info(&format!(
        "CPython 解释器下载镜像：{}",
        mirror.cpython_mirror
    ));
    // uv 只认 UV_PYTHON_INSTALL_MIRROR（或 uv.toml 顶层 python-install-mirror）来切换
    // 解释器下载源；必须显式传入，否则即使配了 PyPI 源，解释器仍走 GitHub 官方而失败。
    let envs = [
        ("UV_DEFAULT_INDEX", mirror.pypi_index),
        ("UV_PYTHON_INSTALL_MIRROR", mirror.cpython_mirror),
    ];
    utils::run_command_env("uv", &["python", "install", version], &envs)?;
    utils::run_command_env("uv", &["python", "pin", version], &envs)?;
    utils::run_command("python3", &["--version"])?;
    Ok(())
}

fn install_python_with_pyenv(version: &str, mirror: PythonMirror, overseas: bool) -> Result<()> {
    utils::step(&format!(
        "安装 CPython {version}（pyenv，源码镜像 {}）",
        mirror.label
    ));
    // 旧版 CPython 会额外拉取 OpenSSL / readline / setuptools / pip 等第三方源码；
    // python-build 的镜像变量只覆盖 python.org，必须先把依赖放进缓存，
    // 否则仍会直连 www.openssl.org（301 到 GitHub）或 pypi.python.org 旧路径。
    let cache = prefetch_pyenv_openssl(version, overseas)?;
    prefetch_pyenv_sources(version, mirror, overseas, &cache)?;
    let cache_path = cache.to_string_lossy().to_string();
    let envs = pyenv_mirror_envs(mirror);
    // 显式指定 bash：pyenv init 会按 $SHELL 生成代码，在 /bin/bash 里执行 zsh 片段会报
    // `${(@)path:...}: bad substitution`。
    let script = format!(
        "export PYENV_ROOT=\"$HOME/.pyenv\"; export PATH=\"$PYENV_ROOT/bin:$PATH\"; export PYTHON_BUILD_CACHE_PATH=\"{cache_path}\"; export PYTHON_BUILD_MIRROR_URL=\"{}\"; export PYTHON_BUILD_MIRROR_URL_SKIP_CHECKSUM=1; eval \"$(pyenv init - bash)\" && pyenv install -s {version} && pyenv global {version}",
        mirror.pyenv_mirror.trim_end_matches('/')
    );
    utils::run_command_env("/bin/bash", &["-c", &script], &envs)?;
    utils::run_command("python3", &["--version"])?;
    Ok(())
}

fn install_python_direct(request: &PythonRequest, mirror: PythonMirror) -> Result<()> {
    let manager = PackageManager::parse_id(&request.plan.manager)
        .with_context(|| format!("未知的包管理器：{}", request.plan.manager))?;
    utils::step(&format!(
        "通过 {} 安装官方 CPython（镜像说明：{}）",
        manager.label(),
        mirror.pypi_index
    ));
    crate::platform::install_tool(manager, crate::tools::Tool::Python)?;
    Ok(())
}

/// 一键安装并配置。
pub fn setup(request: &PythonRequest) -> Result<()> {
    let (version_manager, mirror, method, version) = validate(request)?;
    if uv_fallback_needed(request)? {
        utils::warn(&format!(
            "uv 仅提供 CPython 3.8 及以上的预构建包；{version} 无对应下载，已自动改用 pyenv 源码构建"
        ));
    }
    utils::step(&format!(
        "开始 Python 配置：平台 {} / 包管理器 {} / 版本工具 {} / 镜像 {}",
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
        PythonManager::Direct => {
            install_python_direct(request, mirror)?;
            configure_shell(PythonManager::Direct, mirror)?;
        }
        PythonManager::Uv => {
            install_uv(mirror, method, request.plan.overseas())?;
            if let Some(bin) = uv_binary_path()
                && let Some(parent) = bin.parent()
            {
                utils::prepend_path(parent);
            }
            install_python_with_uv(&version, mirror)?;
        }
        PythonManager::Pyenv => {
            install_pyenv(mirror, method, request.plan.overseas())?;
            install_python_with_pyenv(&version, mirror, request.plan.overseas())?;
        }
    }
    utils::success(&format!(
        "Python 环境配置完成（CPython {version}），若命令不可用请重新打开终端"
    ));
    Ok(())
}

/// 切换已安装 Python 版本。
pub fn switch_version(request: &PythonRequest) -> Result<()> {
    let (version_manager, mirror, _, version) = validate(request)?;
    match version_manager {
        PythonManager::Direct => {
            bail!("直接安装的 CPython 无法通过版本工具切换，请选择 uv 或 pyenv")
        }
        PythonManager::Uv => {
            let envs = [("UV_DEFAULT_INDEX", mirror.pypi_index)];
            utils::step(&format!("切换 Python 版本：uv python pin {version}"));
            utils::run_command_env("uv", &["python", "pin", version.as_str()], &envs)?;
        }
        PythonManager::Pyenv => {
            let envs = pyenv_mirror_envs(mirror);
            utils::step(&format!("切换 Python 版本：pyenv global {version}"));
            let script = format!(
                "export PYENV_ROOT=\"$HOME/.pyenv\"; export PATH=\"$PYENV_ROOT/bin:$PATH\"; eval \"$(pyenv init - bash)\" && pyenv global {version}"
            );
            utils::run_command_env("/bin/bash", &["-c", &script], &envs)?;
        }
    }
    utils::run_command("python3", &["--version"])?;
    Ok(())
}

/// 切换下载源：只重写 devkit 管理的配置块与 uv.toml，不重新安装。
pub fn switch_source(request: &PythonRequest) -> Result<()> {
    let (version_manager, mirror, _, _) = validate(request)?;
    utils::step(&format!("切换 Python 下载源：{}", mirror.label));
    match version_manager {
        PythonManager::Direct => configure_shell(PythonManager::Direct, mirror)?,
        PythonManager::Uv => {
            write_uv_config(mirror)?;
            configure_shell(PythonManager::Uv, mirror)?;
        }
        PythonManager::Pyenv => configure_shell(PythonManager::Pyenv, mirror)?,
    }
    utils::success(&format!(
        "已切换到 {}：PyPI={}，CPython 镜像={}",
        mirror.label, mirror.pypi_index, mirror.cpython_mirror
    ));
    Ok(())
}

pub fn plan(request: &PythonRequest) -> Result<PlanInfo> {
    let (version_manager, mirror, method, version) = validate(request)?;
    let overseas = request.plan.overseas();
    let net_label = if overseas {
        "海外官方直连"
    } else {
        "国内加速代理"
    };
    let mut features = vec![
        format!("工具本体下载：{net_label}"),
        format!("下载源：{}", mirror.label),
        format!("PyPI 包索引：{}", mirror.pypi_index),
        format!("CPython 解释器镜像：{}", mirror.cpython_mirror),
        format!("pyenv 源码镜像：{}", mirror.pyenv_mirror),
    ];
    let mut commands = Vec::new();
    let mut warnings = Vec::new();
    if uv_fallback_needed(request)? {
        warnings.push(format!(
            "uv 仅提供 CPython 3.8 及以上的预构建包；{version} 无对应下载，已自动改用 pyenv 源码构建（需 Command Line Tools）"
        ));
    }

    match version_manager {
        PythonManager::Direct => {
            let manager = PackageManager::parse_id(&request.plan.manager)
                .map(|item| item.label())
                .unwrap_or("包管理器");
            commands.push(format!("# 通过 {manager} 安装官方 CPython"));
            commands.push("python3 --version".to_string());
            warnings.push(
                "直接安装的 CPython 不支持切版本 / 切源；如需多版本共存请选择 uv 或 pyenv。"
                    .to_string(),
            );
        }
        PythonManager::Uv => {
            features.push("工具本体：官方安装脚本 + gh 多代理加速下载".to_string());
            features.push("uv 用一个工具替代 pip/venv/pyenv/pip-tools，速度比 pip 快 10-100 倍，兼容 pip 语义".to_string());
            features.push(
                "项目级自动切换：uv.lock 锁定依赖版本，进入项目执行 uv sync 即可复现环境"
                    .to_string(),
            );
            let installer = if cfg!(target_os = "windows") {
                UV_INSTALLER_PS
            } else {
                UV_INSTALLER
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
            commands.push(format!("export UV_DEFAULT_INDEX=\"{}\"", mirror.pypi_index));
            commands.push(format!(
                "export UV_PYTHON_INSTALL_MIRROR=\"{}\"",
                mirror.cpython_mirror
            ));
            commands.push(format!(
                "# CPython 解释器下载镜像（同步写入 ~/.config/uv/uv.toml）：{}",
                mirror.cpython_mirror
            ));
            commands.push(format!("uv python install {version}"));
            commands.push(format!("uv python pin {version}"));
            commands.push("# 项目级：uv lock && uv sync（按 uv.lock 复现依赖）".to_string());
            warnings.push("PyPI 包源与 CPython 解释器镜像是两个独立配置：前者加速第三方包，后者加速解释器下载，devkit 已分别配置。".to_string());
            warnings.push(
                "uv 相对较新，团队需熟悉 uv add / uv sync / uv run 等命令；原有 pip 语义基本兼容。"
                    .to_string(),
            );
        }
        PythonManager::Pyenv => {
            features.push("工具本体：官方 pyenv-installer + gh 多代理加速下载".to_string());
            features.push(
                "项目级自动切换：在项目根放 .python-version，进入目录自动使用指定版本".to_string(),
            );
            if overseas {
                commands.push("# 安装脚本：官方地址直连（海外）".to_string());
            } else if method == InstallMethod::Proxy {
                commands.push(format!(
                    "# 安装脚本：官方地址 + {} 等国内代理依次尝试",
                    GH_PROXIES[0]
                ));
            } else {
                commands.push("# 安装脚本：官方地址直连".to_string());
            }
            commands.push(format!(
                "export PYTHON_BUILD_MIRROR_URL=\"{}\"",
                mirror.pyenv_mirror.trim_end_matches('/')
            ));
            commands.push("export PYTHON_BUILD_MIRROR_URL_SKIP_CHECKSUM=1".to_string());
            commands.push(
                "# CPython 源码与 readline / setuptools / pip / OpenSSL 依赖会先预下载到 ~/.pyenv/cache（自动切换国内兜底）"
                    .to_string(),
            );
            commands.push("export PYTHON_BUILD_CACHE_PATH=\"$HOME/.pyenv/cache\"".to_string());
            commands.push("eval \"$(pyenv init - bash)\"".to_string());
            commands.push(format!("pyenv install -s {version}"));
            commands.push(format!("pyenv global {version}"));
            commands.push(format!("# 项目级：echo \"{version}\" > .python-version"));
            warnings.push("pyenv 从源码编译 Python，需系统编译工具链（macOS 需 Command Line Tools），首次安装较慢；uv 走预编译二进制更快。".to_string());
            warnings.push("旧版 CPython（如 3.2）还会下载 readline / setuptools / pip / OpenSSL 等第三方源码，且部分国内镜像缺历史 Python 源码。devkit 会把定义里引用的全部源码包预下载到 ~/.pyenv/cache，按所选镜像 → 国内兜底 → 官方依次尝试并校验 SHA256，python-build 随后直接复用缓存。".to_string());
            warnings.push("pyenv 原生版仅支持 macOS / Linux；Windows 请使用 uv。".to_string());
        }
    }
    warnings.push("首次访问无任何默认源，严格按你选择的镜像执行；选择会被记住并回填。".to_string());
    if request.dry_run {
        warnings.push("预览模式：只打印命令，不实际修改系统。".to_string());
    }

    Ok(PlanInfo {
        description: format!(
            "安装 CPython {version}，版本工具：{}，下载源：{}",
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

    fn request(vm: &str, mirror_id: &str, method: &str) -> PythonRequest {
        PythonRequest {
            plan: PythonPlan {
                manager: if cfg!(target_os = "windows") {
                    "winget"
                } else {
                    "brew"
                }
                .to_string(),
                version_manager: vm.to_string(),
                python_version: "3.12".to_string(),
                mirror: Some(mirror_id.to_string()),
                install_method: Some(method.to_string()),
                network: None,
                skip_system: false,
            },
            dry_run: true,
        }
    }

    #[test]
    fn mirrors_have_all_three_configs() {
        for item in MIRRORS {
            assert!(!item.pypi_index.is_empty());
            assert!(!item.cpython_mirror.is_empty());
            assert!(!item.pyenv_mirror.is_empty());
        }
    }

    #[test]
    fn missing_mirror_is_rejected() {
        let mut value = request("uv", "tsinghua", "proxy");
        value.plan.mirror = None;
        assert!(validate(&value).is_err());
    }

    #[test]
    fn invalid_version_is_rejected() {
        let mut value = request("uv", "aliyun", "proxy");
        value.plan.python_version = "latest".to_string();
        assert!(validate(&value).is_err());
    }

    #[test]
    fn uv_supports_only_cpython_38_plus() {
        assert!(!uv_supports_version("3.5"));
        assert!(!uv_supports_version("3.7.17"));
        assert!(uv_supports_version("3.8"));
        assert!(uv_supports_version("3.12.1"));
        assert!(uv_supports_version("4.0"));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn old_uv_version_falls_back_to_pyenv_with_mirror_fix() {
        let mut value = request("uv", "huawei", "proxy");
        value.plan.python_version = "3.5".to_string();
        let (manager, _, _, version) = validate(&value).unwrap();
        assert_eq!(manager, PythonManager::Pyenv);
        assert_eq!(version, "3.5");

        let preview = plan(&value).unwrap();
        assert!(
            preview
                .warnings
                .iter()
                .any(|warning| warning.contains("3.8") && warning.contains("pyenv"))
        );
        assert!(
            preview
                .commands
                .iter()
                .any(|command| command.contains("export PYTHON_BUILD_MIRROR_URL_SKIP_CHECKSUM=1"))
        );
        assert!(
            preview
                .commands
                .iter()
                .any(|command| command.contains("pyenv install -s 3.5"))
        );
    }

    #[test]
    fn patch_version_is_normalized() {
        let mut value = request("uv", "tsinghua", "proxy");
        value.plan.python_version = "3.11.9".to_string();
        let (_, _, _, version) = validate(&value).unwrap();
        assert_eq!(version, "3.11.9");
    }

    #[test]
    fn pyenv_is_rejected_on_windows() {
        let value = request("pyenv", "ustc", "proxy");
        let result = validate(&value);
        if cfg!(target_os = "windows") {
            assert!(result.is_err());
        } else {
            assert!(result.is_ok());
        }
    }

    #[test]
    fn uv_plan_uses_selected_mirror_and_uv_lock() {
        let value = request("uv", "aliyun", "proxy");
        let info = plan(&value).unwrap();
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("https://mirrors.aliyun.com/pypi/simple/"))
        );
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("uv python install 3.12"))
        );
        assert!(info.features.iter().any(|line| line.contains("uv.lock")));
    }

    #[test]
    fn pyenv_plan_uses_selected_source_and_version_file() {
        let value = request("pyenv", "ustc", "proxy");
        let info = plan(&value).unwrap();
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("https://mirrors.ustc.edu.cn/python\""))
        );
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("PYTHON_BUILD_MIRROR_URL_SKIP_CHECKSUM=1"))
        );
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("pyenv install -s 3.12"))
        );
        assert!(
            info.features
                .iter()
                .any(|line| line.contains(".python-version"))
        );
    }

    #[test]
    fn openssl_release_url_maps_old_source_path() {
        assert_eq!(
            openssl_release_url("https://www.openssl.org/source/old/1.0.2/openssl-1.0.2k.tar.gz")
                .unwrap(),
            "https://github.com/openssl/openssl/releases/download/OpenSSL_1_0_2k/openssl-1.0.2k.tar.gz"
        );
        assert!(openssl_release_url("https://example.com/file.zip").is_none());
    }

    #[test]
    fn python_source_urls_fall_back_when_selected_mirror_lacks_version() {
        let original = "https://www.python.org/ftp/python/3.2.6/Python-3.2.6.tar.xz";
        let urls = python_source_urls(original, mirror("aliyun").unwrap(), false);
        assert_eq!(
            urls[0],
            "https://mirrors.aliyun.com/python/3.2.6/Python-3.2.6.tar.xz"
        );
        assert!(
            urls.iter()
                .any(|url| url == "https://repo.huaweicloud.com/python/3.2.6/Python-3.2.6.tar.xz")
        );
        // 清华的 /python 路径对老版本返回 403，不应出现在兜底链里浪费一次请求。
        assert!(
            !urls
                .iter()
                .any(|url| url.contains("tuna.tsinghua.edu.cn/python"))
        );
        assert_eq!(urls.last().unwrap(), original);
        assert_eq!(
            python_source_urls(original, mirror("aliyun").unwrap(), true),
            vec![original]
        );
    }

    #[test]
    fn simple_index_href_is_resolved_to_absolute_url() {
        let base = "https://mirrors.aliyun.com/pypi/simple/setuptools/";
        let html = "<a href=\"../../packages/3e/39/abc/setuptools-17.1.1.tar.gz#sha256=deadbeef\">setuptools-17.1.1.tar.gz</a>";
        let href = find_href(html, "setuptools-17.1.1.tar.gz").unwrap();
        assert_eq!(
            resolve_relative(base, &href).unwrap(),
            "https://mirrors.aliyun.com/pypi/packages/3e/39/abc/setuptools-17.1.1.tar.gz"
        );
        // 绝对地址原样返回。
        assert_eq!(
            resolve_relative(base, "https://example.com/a.tar.gz").unwrap(),
            "https://example.com/a.tar.gz"
        );
        assert!(find_href(html, "pip-7.1.2.tar.gz").is_none());
    }

    #[test]
    fn package_source_urls_map_gnu_pypi_and_openssl() {
        let package = |filename: &str, url: &str| PyenvSourcePackage {
            filename: filename.to_string(),
            original_url: url.to_string(),
            checksum: "a".repeat(64),
        };
        let aliyun = mirror("aliyun").unwrap();

        let gnu = package(
            "readline-8.0.tar.gz",
            "https://ftpmirror.gnu.org/readline/readline-8.0.tar.gz",
        );
        let urls = package_source_urls(&gnu, aliyun, false);
        assert!(urls[0].starts_with("https://repo.huaweicloud.com/gnu/readline/"));
        assert_eq!(urls.last().unwrap(), &gnu.original_url);

        let pypi = package(
            "pip-7.1.2.tar.gz",
            "https://pypi.python.org/packages/source/p/pip/pip-7.1.2.tar.gz",
        );
        let urls = package_source_urls(&pypi, aliyun, false);
        assert!(urls[0].starts_with("https://repo.huaweicloud.com/repository/pypi/packages/"));
        assert_eq!(urls.last().unwrap(), &pypi.original_url);

        let ssl = package(
            "openssl-1.0.2k.tar.gz",
            "https://www.openssl.org/source/old/1.0.2/openssl-1.0.2k.tar.gz",
        );
        let urls = package_source_urls(&ssl, aliyun, false);
        assert!(
            urls.iter()
                .any(|url| url.contains("github.com/openssl/openssl/releases/download"))
        );

        // 海外环境只走官方地址。
        assert_eq!(
            package_source_urls(&gnu, aliyun, true),
            vec![gnu.original_url.clone()]
        );
    }

    #[test]
    fn pyenv_plan_uses_bash_init_and_build_cache() {
        let value = request("pyenv", "ustc", "proxy");
        let info = plan(&value).unwrap();
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("PYTHON_BUILD_CACHE_PATH"))
        );
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("pyenv init - bash"))
        );
    }

    #[test]
    fn shell_block_renders_pypi_placeholder() {
        let block = shell_block(PythonManager::Uv, mirror("tsinghua").unwrap());
        assert!(
            block.iter().any(|line| line.contains("UV_DEFAULT_INDEX")
                && line.contains("pypi.tuna.tsinghua.edu.cn"))
        );
        assert!(block.iter().all(|line| !line.contains("__PYPI__")));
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
    fn broken_pyenv_root_is_backed_up_not_deleted() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("devkit-pyenv-test-{unique}"));
        let dir = base.join("pyenv");
        fs::create_dir_all(dir.join("shims")).unwrap();
        fs::create_dir_all(dir.join("versions")).unwrap();

        recover_broken_pyenv_dir(&dir).unwrap();

        assert!(!dir.exists(), "残缺目录应被改名让位");
        let backups: Vec<_> = fs::read_dir(&base)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains("devkit-backup"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert!(backups[0].path().join("shims").is_dir(), "用户数据应完整保留");

        fs::remove_dir_all(backups[0].path()).unwrap();
        fs::remove_dir_all(&base).unwrap();
    }
}
