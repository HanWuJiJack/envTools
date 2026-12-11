//! 系统准备模块：与语言选择无关的 macOS 前置环境。
//! 提供 macOS 版本检测、按系统版本筛选的 Xcode 兼容版本、Xcode xip 自动安装（xcodes CLI）、
//! 以及走国内镜像的 Homebrew 安装。Windows 平台上所有操作返回明确的不支持提示。

#![allow(dead_code, unused_imports)]

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use crate::brew_source::{self, BrewSource, BrewSourceRequest};
use crate::platform;
use crate::utils::{self, is_dry_run};

/// 官方安装脚本；git 仓库地址通过 HOMEBREW_BREW_GIT_REMOTE / HOMEBREW_CORE_GIT_REMOTE 改为国内镜像。
const BREW_INSTALL_URL: &str = "https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh";
/// raw.githubusercontent.com 在国内常不可达。安装脚本本身也走公开加速代理，依次尝试。
/// 与 fnm 下载共用同一批代理；脚本是官方原文，代理仅做透明转发。
const GITHUB_RAW_PROXIES: [&str; 3] = [
    "https://ghfast.top",
    "https://gh-proxy.com",
    "https://ghproxy.net",
];

/// 返回 Homebrew 安装脚本的候选下载地址：原始地址 + 各加速代理，按顺序尝试。
fn brew_install_urls() -> Vec<String> {
    let mut urls = vec![BREW_INSTALL_URL.to_string()];
    let path = BREW_INSTALL_URL;
    urls.extend(
        GITHUB_RAW_PROXIES
            .iter()
            .map(|proxy| format!("{}/{}", proxy.trim_end_matches('/'), path)),
    );
    urls
}
/// xcodereleases.com 提供的机器可读数据源；每次进程启动读取一次。
const XCODE_DATA_URL: &str = "https://xcodereleases.com/data.json";
/// 页面只保留 5～10 个可选版本，避免列表过长。
const MAX_XCODE_OPTIONS: usize = 8;

#[derive(Serialize, Clone)]
pub struct XcodeOption {
    pub version: String,
    pub label: String,
    pub build: String,
    pub min_macos: String,
    pub recommended: bool,
    /// xcodereleases.com 给出的 Apple 官方 xip 地址；直链需要 Apple ID 登录。
    pub download_url: String,
    pub release_notes: String,
}

#[derive(Serialize)]
pub struct SystemStatus {
    pub supported: bool,
    pub os: &'static str,
    pub os_version: String,
    pub os_major: u32,
    pub arch_label: String,
    pub clt_installed: bool,
    pub xcode_installed: bool,
    pub xcode_version: String,
    pub xcode_options: Vec<XcodeOption>,
    pub xcode_data_source: &'static str,
    pub xcode_data_url: &'static str,
    pub xcode_data_count: usize,
    pub brew_installed: bool,
    pub brew_prefix: String,
    pub xcodes_installed: bool,
}

#[derive(Deserialize)]
pub struct XcodeInstallRequest {
    pub version: String,
    #[serde(default)]
    pub apple_id: String,
    #[serde(default)]
    pub apple_password: String,
    #[serde(default)]
    pub experimental_unxip: bool,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Deserialize)]
pub struct BrewInstallRequest {
    /// 用户主动选择的 brew 镜像源 id，不接受默认。
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

impl BrewInstallRequest {
    pub fn source(&self) -> anyhow::Result<&str> {
        self.source
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("请先主动选择 Homebrew 镜像源，再安装 Homebrew"))
    }
}

#[derive(Serialize)]
pub struct XcodePlan {
    pub description: String,
    pub features: Vec<String>,
    pub commands: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Serialize)]
pub struct BrewPlan {
    pub description: String,
    pub features: Vec<String>,
    pub commands: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Serialize)]
pub struct CltPlan {
    pub description: String,
    pub features: Vec<String>,
    pub commands: Vec<String>,
    pub warnings: Vec<String>,
}

/// Xcode 版本 → 最低 macOS 版本。数据来自 https://xcodereleases.com/ 的正式版（Release）条目（2026-12）。
/// 仅收录正式版；RC / beta 不作为开发环境的兼容选项。
struct XcodeRelease {
    version: &'static str,
    min_major: u32,
    min_minor: u32,
}

const XCODE_RELEASES: [XcodeRelease; 22] = [
    XcodeRelease {
        version: "27.2",
        min_major: 26,
        min_minor: 6,
    },
    XcodeRelease {
        version: "27.1",
        min_major: 26,
        min_minor: 6,
    },
    XcodeRelease {
        version: "27.0",
        min_major: 26,
        min_minor: 6,
    },
    XcodeRelease {
        version: "26.6",
        min_major: 26,
        min_minor: 2,
    },
    XcodeRelease {
        version: "26.5",
        min_major: 26,
        min_minor: 2,
    },
    XcodeRelease {
        version: "26.4.1",
        min_major: 26,
        min_minor: 2,
    },
    XcodeRelease {
        version: "26.4",
        min_major: 26,
        min_minor: 2,
    },
    XcodeRelease {
        version: "26.3",
        min_major: 15,
        min_minor: 6,
    },
    XcodeRelease {
        version: "26.2",
        min_major: 15,
        min_minor: 6,
    },
    XcodeRelease {
        version: "26.1.1",
        min_major: 15,
        min_minor: 6,
    },
    XcodeRelease {
        version: "26.1",
        min_major: 15,
        min_minor: 6,
    },
    XcodeRelease {
        version: "26.0.1",
        min_major: 15,
        min_minor: 6,
    },
    XcodeRelease {
        version: "26.0",
        min_major: 15,
        min_minor: 6,
    },
    XcodeRelease {
        version: "16.4",
        min_major: 15,
        min_minor: 3,
    },
    XcodeRelease {
        version: "16.3",
        min_major: 15,
        min_minor: 2,
    },
    XcodeRelease {
        version: "16.2",
        min_major: 14,
        min_minor: 5,
    },
    XcodeRelease {
        version: "16.1",
        min_major: 14,
        min_minor: 5,
    },
    XcodeRelease {
        version: "16.0",
        min_major: 14,
        min_minor: 5,
    },
    XcodeRelease {
        version: "15.4",
        min_major: 14,
        min_minor: 0,
    },
    XcodeRelease {
        version: "15.3",
        min_major: 14,
        min_minor: 0,
    },
    XcodeRelease {
        version: "15.2",
        min_major: 13,
        min_minor: 5,
    },
    XcodeRelease {
        version: "15.1",
        min_major: 13,
        min_minor: 5,
    },
];

/// xcodereleases.com 的正式版条目（运行时从 data.json 读取）。
#[derive(Clone)]
struct XcodeEntry {
    version: String,
    build: String,
    min_major: u32,
    min_minor: u32,
    download_url: String,
    release_notes: String,
    /// 为空表示通用包；否则只适配列出的架构。
    architectures: Vec<String>,
}

struct XcodeCatalog {
    entries: Vec<XcodeEntry>,
    source: &'static str,
}

static XCODE_CATALOG: OnceLock<XcodeCatalog> = OnceLock::new();

fn parse_min_version(text: &str) -> (u32, u32) {
    let mut parts = text.trim().split('.');
    let major = parts
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let minor = parts
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    (major, minor)
}

fn fetch_xcode_bytes() -> Result<Vec<u8>> {
    let mut last_error = String::new();
    // 该站点偶发 TLS 连接失败；短超时 + 多次尝试，避免启动被单次网络抖动拖住。
    for _ in 0..3 {
        match Command::new("curl")
            .args([
                "-fsSL",
                "--connect-timeout",
                "8",
                "--max-time",
                "12",
                XCODE_DATA_URL,
            ])
            .output()
        {
            Ok(output) if output.status.success() => return Ok(output.stdout),
            Ok(output) => {
                last_error = format!("curl 退出码 {:?}", output.status.code());
            }
            Err(error) => last_error = error.to_string(),
        }
    }
    bail!("读取 {XCODE_DATA_URL} 失败：{last_error}")
}

fn parse_xcode_entries(bytes: &[u8]) -> Result<Vec<XcodeEntry>> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).context("Xcode 数据源不是合法 JSON")?;
    let items = value
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Xcode 数据源顶层不是数组"))?;
    let mut entries = Vec::new();
    for item in items {
        if item["version"]["release"]["release"].as_bool() != Some(true) {
            continue;
        }
        let Some(version) = item["version"]["number"].as_str() else {
            continue;
        };
        let Some(requires) = item["requires"].as_str() else {
            continue;
        };
        let (min_major, min_minor) = parse_min_version(requires);
        let architectures = item["links"]["download"]["architectures"]
            .as_array()
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        entries.push(XcodeEntry {
            version: version.to_string(),
            build: item["version"]["build"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            min_major,
            min_minor,
            download_url: item["links"]["download"]["url"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            release_notes: item["links"]["notes"]["url"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            architectures,
        });
    }
    Ok(entries)
}

fn xcode_cache_path() -> Result<PathBuf> {
    Ok(utils::home_dir()?.join(".devkit").join("xcode-data.json"))
}

fn load_xcode_catalog() -> XcodeCatalog {
    match fetch_xcode_bytes() {
        Ok(bytes) => match parse_xcode_entries(&bytes) {
            Ok(entries) if !entries.is_empty() => {
                if let Ok(path) = xcode_cache_path()
                    && let Some(parent) = path.parent()
                    && fs::create_dir_all(parent).is_ok()
                {
                    let _ = fs::write(&path, &bytes);
                }
                return XcodeCatalog {
                    entries,
                    source: "xcodereleases.com（实时）",
                };
            }
            Ok(_) => utils::warn("Xcode 数据源中没有正式版条目，改用本地数据"),
            Err(error) => utils::warn(&format!("Xcode 数据源解析失败，改用本地数据：{error:#}")),
        },
        Err(error) => utils::warn(&format!("读取 Xcode 数据源失败：{error:#}")),
    }

    // 网络失败时先读上次成功抓取的缓存（仍来自 xcodereleases.com）。
    if let Ok(path) = xcode_cache_path()
        && let Ok(bytes) = fs::read(&path)
        && let Ok(entries) = parse_xcode_entries(&bytes)
        && !entries.is_empty()
    {
        return XcodeCatalog {
            entries,
            source: "xcodereleases.com（本地缓存）",
        };
    }

    XcodeCatalog {
        entries: XCODE_RELEASES
            .iter()
            .map(|release| XcodeEntry {
                version: release.version.to_string(),
                build: String::new(),
                min_major: release.min_major,
                min_minor: release.min_minor,
                download_url: String::new(),
                release_notes: String::new(),
                architectures: Vec::new(),
            })
            .collect(),
        source: "内置兼容表（数据源不可用）",
    }
}

/// 进程启动后读取一次数据源；后续接口复用同一份列表。
pub fn warm_xcode_catalog() {
    let _ = xcode_catalog();
}

fn xcode_catalog() -> &'static XcodeCatalog {
    XCODE_CATALOG.get_or_init(load_xcode_catalog)
}

fn arch_supported(entry: &XcodeEntry, arch: &str) -> bool {
    entry.architectures.is_empty() || entry.architectures.iter().any(|value| value == arch)
}

/// 从数据源里筛出当前系统可用版本：兼容 macOS、匹配芯片、按版本去重、最多 8 个。
fn compatible_xcodes_from_catalog(major: u32, minor: u32, arch: &str) -> Vec<XcodeOption> {
    let catalog = xcode_catalog();
    let mut seen = HashSet::new();
    let mut options = Vec::new();
    for entry in &catalog.entries {
        if seen.contains(&entry.version)
            || !version_supported(major, minor, entry.min_major, entry.min_minor)
            || !arch_supported(entry, arch)
        {
            continue;
        }
        seen.insert(entry.version.clone());
        // arm64 优先选 Apple Silicon 专用包（数据源中排在 Universal 之前），体积更小。
        options.push(XcodeOption {
            label: if entry.build.is_empty() {
                format!("Xcode {}", entry.version)
            } else {
                format!("Xcode {}（build {}）", entry.version, entry.build)
            },
            version: entry.version.clone(),
            build: entry.build.clone(),
            min_macos: format!("{}.{}", entry.min_major, entry.min_minor),
            recommended: options.is_empty(),
            download_url: entry.download_url.clone(),
            release_notes: entry.release_notes.clone(),
        });
        if options.len() >= MAX_XCODE_OPTIONS {
            break;
        }
    }
    options
}

fn find_xcode_entry(version: &str, arch: &str) -> Option<&'static XcodeEntry> {
    xcode_catalog()
        .entries
        .iter()
        .find(|entry| entry.version == version && arch_supported(entry, arch))
}

fn macos_version_parts() -> (String, u32, u32) {
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .ok()
            .filter(|o| o.status.success());
        let full = output
            .as_ref()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let mut parts = full.split('.');
        let major = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let minor = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        (full, major, minor)
    }
    #[cfg(not(target_os = "macos"))]
    {
        (String::new(), 0, 0)
    }
}

fn version_supported(
    current_major: u32,
    current_minor: u32,
    min_major: u32,
    min_minor: u32,
) -> bool {
    current_major > min_major || (current_major == min_major && current_minor >= min_minor)
}

fn compatible_xcodes(major: u32, minor: u32) -> Vec<XcodeOption> {
    XCODE_RELEASES
        .iter()
        .filter(|release| version_supported(major, minor, release.min_major, release.min_minor))
        .enumerate()
        .map(|(index, release)| XcodeOption {
            version: release.version.to_string(),
            label: format!("Xcode {}", release.version),
            build: String::new(),
            min_macos: format!("{}.{}", release.min_major, release.min_minor),
            recommended: index == 0,
            download_url: String::new(),
            release_notes: String::new(),
        })
        .collect()
}

fn xcode_installed_version() -> String {
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = Command::new("xcodebuild").arg("-version").output()
            && output.status.success()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            if let Some(line) = text.lines().next() {
                return line.trim().to_string();
            }
        }
    }
    String::new()
}

pub fn status_info() -> SystemStatus {
    let (os_version, os_major, os_minor) = macos_version_parts();
    let is_macos = cfg!(target_os = "macos");
    let mac = platform::mac_info();

    SystemStatus {
        supported: is_macos,
        os: platform::current_os(),
        os_version,
        os_major,
        arch_label: mac
            .as_ref()
            .map(|m| m.arch_label.to_string())
            .unwrap_or_default(),
        clt_installed: mac.as_ref().map(|m| m.clt_installed).unwrap_or(false),
        xcode_installed: mac.as_ref().map(|m| m.xcode_installed).unwrap_or(false),
        xcode_version: xcode_installed_version(),
        xcode_options: if is_macos {
            let arch = mac.as_ref().map(|m| m.arch).unwrap_or("x86_64");
            compatible_xcodes_from_catalog(os_major, os_minor, arch)
        } else {
            Vec::new()
        },
        xcode_data_source: xcode_catalog().source,
        xcode_data_url: XCODE_DATA_URL,
        xcode_data_count: xcode_catalog().entries.len(),
        brew_installed: mac.as_ref().map(|m| m.brew_installed).unwrap_or(false),
        brew_prefix: mac
            .as_ref()
            .map(|m| m.brew_prefix.to_string())
            .unwrap_or_default(),
        xcodes_installed: utils::command_exists("xcodes"),
    }
}

/// Command Line Tools 的计划：新电脑必须先完成这一步，Homebrew 依赖它提供的 git / curl / 编译器。
pub fn clt_plan() -> CltPlan {
    CltPlan {
        description: "安装与当前 macOS 匹配的 Xcode Command Line Tools".to_string(),
        features: vec![
            "提供 git、curl、clang 等基础编译工具，是 Homebrew 的前置依赖".to_string(),
            "由系统自动匹配当前 macOS 版本，无需手动选版本号".to_string(),
        ],
        commands: vec![
            "xcode-select --install".to_string(),
            "# 在系统弹窗中点击“安装”，完成后本任务会自动继续".to_string(),
        ],
        warnings: vec![
            "系统安装窗口可能不在前台，请留意 Dock 中的安装器图标。".to_string(),
            "若已安装完整 Xcode，则 CLT 已随 Xcode 提供，无需重复安装。".to_string(),
        ],
    }
}

pub fn install_clt() -> Result<()> {
    utils::step("安装 Xcode Command Line Tools（Homebrew 前置依赖）");
    platform::install_command_line_tools()?;
    Ok(())
}

/// 判断 Homebrew 前置依赖是否缺失；brew 已存在时不阻塞。
fn brew_prerequisite_missing(clt_installed: bool, brew_installed: bool) -> bool {
    !brew_installed && !clt_installed
}

fn require_clt_before_brew(dry_run: bool) -> Result<()> {
    if dry_run {
        return Ok(());
    }
    let missing = platform::mac_info()
        .map(|mac| brew_prerequisite_missing(mac.clt_installed, mac.brew_installed))
        .unwrap_or(false);
    if missing {
        bail!(
            "安装 Homebrew 前必须先安装 Xcode Command Line Tools：请在系统准备中点击“安装 Command Line Tools”，按系统弹窗完成安装后重试"
        );
    }
    Ok(())
}

/// 完整 Xcode 通过 xcodes CLI 安装，而 xcodes 由 brew 安装；新电脑需先装 CLT + brew。
fn xcode_prerequisite_missing(xcodes_installed: bool, brew_installed: bool) -> bool {
    !xcodes_installed && !brew_installed
}

fn require_brew_before_xcode(dry_run: bool) -> Result<()> {
    if dry_run {
        return Ok(());
    }
    let missing = platform::mac_info()
        .map(|mac| xcode_prerequisite_missing(utils::command_exists("xcodes"), mac.brew_installed))
        .unwrap_or(false);
    if missing {
        bail!(
            "安装完整 Xcode 需要 xcodes CLI，而 xcodes 由 Homebrew 提供：请先安装 Command Line Tools 与 Homebrew，再回来安装 Xcode"
        );
    }
    Ok(())
}

/// 校验用户所选 Xcode 版本是否与当前 macOS 兼容。
fn validate_xcode_version(request: &XcodeInstallRequest) -> Result<()> {
    let (_, major, minor) = macos_version_parts();
    let wanted = request.version.trim();
    #[cfg(target_os = "macos")]
    let found = {
        let arch = platform::mac_info().map(|mac| mac.arch).unwrap_or("x86_64");
        xcode_catalog().entries.iter().any(|entry| {
            entry.version == wanted
                && version_supported(major, minor, entry.min_major, entry.min_minor)
                && arch_supported(entry, arch)
        })
    };
    #[cfg(not(target_os = "macos"))]
    let found = XCODE_RELEASES.iter().any(|release| {
        release.version == wanted
            && version_supported(major, minor, release.min_major, release.min_minor)
    });
    if !found {
        bail!(
            "Xcode {} 与当前 macOS 不兼容或未收录，请从兼容版本列表中选择",
            wanted
        );
    }
    Ok(())
}

pub fn xcode_plan(request: &XcodeInstallRequest) -> Result<XcodePlan> {
    validate_xcode_version(request)?;
    let version = request.version.trim();
    let arch = platform::mac_info().map(|mac| mac.arch).unwrap_or("x86_64");
    let entry = find_xcode_entry(version, arch);
    let mut features = vec![
        format!("安装与当前 macOS 兼容的 Xcode {version}（xcodes CLI 下载官方 xip 并自动展开）"),
        format!("安装后执行 xcodes select {version}，让命令行工具指向该版本"),
        "前置顺序：Command Line Tools → Homebrew → xcodes → 完整 Xcode".to_string(),
        "凭据仅在本次任务内通过环境变量传给 xcodes，不写入日志或配置".to_string(),
    ];
    if let Some(entry) = entry {
        features.push(format!(
            "版本与下载地址来自 xcodereleases.com：{}",
            entry.download_url
        ));
        if !entry.release_notes.is_empty() {
            features.push(format!("Apple 发布说明：{}", entry.release_notes));
        }
    }
    if request.experimental_unxip {
        features
            .push("启用实验性快速解压（--experimental-unxip，速度快但内存占用更高）".to_string());
    }

    let mut commands = Vec::new();
    if !utils::command_exists("xcodes") {
        commands.push("brew install xcodesorg/made/xcodes".to_string());
        commands.push("brew install aria2   # 可选：加速 Xcode 下载".to_string());
    }
    if let Some(entry) = entry {
        commands.push(format!(
            "# Apple 官方 xip（xcodereleases.com 数据源，直链需 Apple ID 登录）：{}",
            entry.download_url
        ));
    }
    let mut install = format!("xcodes install {version}");
    if request.experimental_unxip {
        install.push_str(" --experimental-unxip");
    }
    commands.push(install);
    commands.push(format!("xcodes select {version}"));

    let mut warnings = vec![
        "Xcode 体积通常为数 GB，下载与展开耗时较长；建议使用 aria2 加速。".to_string(),
        "xcodes 下载需要 Apple ID（可用 app 专用密码），安装收尾需要管理员权限（sudo）。"
            .to_string(),
        "Web 后台任务无法交互式输入 sudo 密码；若未配置免密 sudo，建议按预览命令在自己终端执行。"
            .to_string(),
        "Apple 的 xip 直链需要 Apple ID 登录，后台下载由 xcodes 使用已配置的 Apple ID 完成。"
            .to_string(),
    ];
    if !utils::command_exists("xcodes") {
        warnings.push(
            "xcodes 由 Homebrew 安装：新电脑请先在系统准备中安装 Command Line Tools 和 Homebrew。"
                .to_string(),
        );
    }

    Ok(XcodePlan {
        description: format!("使用 xcodes 自动下载并安装 Xcode {version}"),
        features,
        commands,
        warnings,
    })
}

pub fn install_xcode(request: &XcodeInstallRequest) -> Result<()> {
    validate_xcode_version(request)?;
    require_brew_before_xcode(request.dry_run)?;
    let version = request.version.trim();

    utils::step(&format!("安装 Xcode {version}（xcodes 官方 xip）"));
    if let Some(entry) = find_xcode_entry(
        version,
        platform::mac_info().map(|mac| mac.arch).unwrap_or("x86_64"),
    ) {
        utils::info(&format!(
            "xcodereleases.com 提供的 Apple 官方 xip：{}（直链需 Apple ID 登录，下载由 xcodes 鉴权完成）",
            entry.download_url
        ));
    }

    if !utils::command_exists("xcodes") {
        utils::step("安装 xcodes CLI");
        utils::run_command("brew", &["install", "xcodesorg/made/xcodes"])?;
        if !is_dry_run() {
            utils::prepend_path(Path::new("/usr/local/bin"));
            utils::prepend_path(Path::new("/opt/homebrew/bin"));
        }
        if !utils::command_exists("xcodes") && !is_dry_run() {
            bail!("xcodes 安装结束但不在 PATH 中，请重新打开终端后重试");
        }
        // aria2 可显著加速 Xcode 下载，缺失时尝试安装但不阻塞流程。
        if !utils::command_exists("aria2c") {
            utils::info("aria2 未安装，尝试安装以加速下载（失败不影响安装）");
            utils::run_command_soft("brew", &["install", "aria2"]);
        }
    }

    let mut args: Vec<String> = vec!["install".into(), version.into()];
    if request.experimental_unxip {
        args.push("--experimental-unxip".into());
    }
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();

    let mut envs: Vec<(&str, &str)> = Vec::new();
    if !request.apple_id.trim().is_empty() {
        envs.push(("XCODES_USERNAME", request.apple_id.trim()));
    }
    if !request.apple_password.trim().is_empty() {
        envs.push(("XCODES_PASSWORD", request.apple_password.trim()));
    }
    envs.push(("XCODES_NO_UPDATE_CHECK", "1"));

    utils::info("开始下载官方 xip（凭据仅通过环境变量传递，不会出现在日志中）");
    utils::run_command_env("xcodes", &borrowed, &envs)?;

    utils::step(&format!("切换到 Xcode {version}"));
    utils::run_command("xcodes", &["select", version])?;

    utils::success(&format!("Xcode {version} 安装完成并已设为当前版本"));
    Ok(())
}

pub fn brew_plan(request: &BrewInstallRequest) -> Result<BrewPlan> {
    let source_id = request.source()?;
    let source = brew_source::BrewSource::parse(source_id)
        .with_context(|| format!("未知的 Homebrew 源：{source_id}"))?;
    let prefix = platform::mac_info()
        .map(|m| m.brew_prefix.to_string())
        .unwrap_or_else(|| "/usr/local".to_string());

    let features = vec![
        "安装脚本本身走国内加速代理（ghfast / gh-proxy / ghproxy 依次尝试），避免 raw.githubusercontent.com 超时"
            .to_string(),
        format!(
            "brew / core / cask 的 git 仓库从「{}」镜像克隆，API 与 bottle 域名一并切换到该源",
            source.label
        ),
        format!("安装到当前芯片对应的 {prefix} 前缀"),
        "幂等写入 brew shellenv 与镜像配置，新终端自动生效".to_string(),
    ];
    let commands = vec![
        "# ① 安装脚本：原始地址 + 国内加速代理依次尝试".to_string(),
        format!("#    {}", brew_install_urls().join("\n#    ")),
        format!("# ② git 仓库走 {} 镜像", source.label),
        format!("# HOMEBREW_BREW_GIT_REMOTE={}", source.brew_remote),
        format!("# HOMEBREW_CORE_GIT_REMOTE={}", source.core_remote),
        format!("/bin/bash -c \"$(curl -fsSL {BREW_INSTALL_URL})\""),
        format!("eval \"$({prefix}/bin/brew shellenv)\""),
    ];

    let mut warnings = Vec::new();
    let mac = platform::mac_info();
    if let Some(mac) = mac
        && brew_prerequisite_missing(mac.clt_installed, mac.brew_installed)
    {
        warnings.push(
            "新电脑必须先安装 Xcode Command Line Tools：Homebrew 依赖它提供的 git / curl / 编译器。"
                .to_string(),
        );
    }

    Ok(BrewPlan {
        description: format!("通过国内镜像安装 Homebrew（{}）", source.label),
        features,
        commands,
        warnings,
    })
}

/// 幂等写入 brew shellenv 到 shell 配置，确保新终端能找到 brew。
fn ensure_brew_shellenv(prefix: &str) -> Result<()> {
    if is_dry_run() {
        utils::info("[dry-run] 将写入 brew shellenv 到 shell 配置");
        return Ok(());
    }
    let home = utils::home_dir()?;
    let shell = std::env::var("SHELL").unwrap_or_default();
    let profile = if shell.ends_with("zsh") {
        home.join(".zshrc")
    } else {
        home.join(".bashrc")
    };
    let existing = std::fs::read_to_string(&profile).unwrap_or_default();
    let line = format!("eval \"$({prefix}/bin/brew shellenv)\"");
    if existing.contains(&line) {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.ends_with('\n') && !updated.is_empty() {
        updated.push('\n');
    }
    updated.push_str("\n# >>> devkit brew shellenv >>>\n");
    updated.push_str(&line);
    updated.push_str("\n# <<< devkit brew shellenv <<<\n");
    std::fs::write(&profile, updated).with_context(|| format!("无法写入 {}", profile.display()))?;
    utils::info(&format!("已写入 brew shellenv 到 {}", profile.display()));
    Ok(())
}

pub fn install_brew(request: &BrewInstallRequest) -> Result<()> {
    let source_id = request.source()?.to_string();
    require_clt_before_brew(request.dry_run)?;
    let source = brew_source::BrewSource::parse(&source_id)
        .with_context(|| format!("未知的 Homebrew 源：{source_id}"))?;
    let arch = platform::mac_info();
    let prefix = arch
        .as_ref()
        .map(|m| m.brew_prefix.to_string())
        .unwrap_or_else(|| "/usr/local".to_string());

    if arch.as_ref().map(|m| m.brew_installed).unwrap_or(false) {
        utils::info(&format!("Homebrew 已安装在 {prefix}，跳过"));
        if !is_dry_run() {
            utils::prepend_path(Path::new(&format!("{prefix}/bin")));
        }
        // 即便已安装，也按用户选择应用镜像配置（幂等）。
        brew_source::apply(&BrewSourceRequest {
            source: source.id.to_string(),
            skip_remote: false,
            dry_run: request.dry_run,
        })?;
        return Ok(());
    }

    utils::step(&format!(
        "安装 Homebrew（走{}镜像，前缀 {prefix}）",
        source.label
    ));
    let script = utils::temp_path("homebrew-install.sh");
    let used_url = utils::download_file_with_fallback(&brew_install_urls(), &script)?;
    utils::info(&format!("安装脚本下载完成，使用通道：{used_url}"));
    let script_path = script.to_string_lossy().to_string();

    // 安装期就把 API / bottle 域名指向所选镜像，让首次 update / 装 bottle 也走国内源。
    // official 源不设置这两个变量，交给 Homebrew 默认行为。
    let mut install_env: Vec<(&str, &str)> = vec![
        ("NONINTERACTIVE", "1"),
        ("HOMEBREW_BREW_GIT_REMOTE", source.brew_remote),
        ("HOMEBREW_CORE_GIT_REMOTE", source.core_remote),
        ("HOMEBREW_NO_ANALYTICS_THIS_RUN", "1"),
    ];
    if source.id != "official" {
        install_env.push(("HOMEBREW_API_DOMAIN", source.api_domain));
        install_env.push(("HOMEBREW_BOTTLE_DOMAIN", source.bottle_domain));
    }
    utils::run_command_env("/bin/bash", &[script_path.as_str()], &install_env)?;

    if !is_dry_run() {
        utils::prepend_path(Path::new(&format!("{prefix}/bin")));
    }

    ensure_brew_shellenv(&prefix)?;

    // 写入 API / bottle 镜像环境变量（brew 4.x 的元数据与二进制均走这两个域名）。
    brew_source::apply(&BrewSourceRequest {
        source: source.id.to_string(),
        skip_remote: true,
        dry_run: request.dry_run,
    })?;

    utils::success(&format!(
        "Homebrew 安装完成（{prefix}，镜像：{}）",
        source.label
    ));
    Ok(())
}

/// 提交任务前的校验：预览模式只检查参数，实际执行时检查前置依赖链。
pub fn validate_brew_install(request: &BrewInstallRequest) -> Result<()> {
    brew_plan(request)?;
    require_clt_before_brew(request.dry_run)
}

pub fn validate_xcode_install(request: &XcodeInstallRequest) -> Result<()> {
    xcode_plan(request)?;
    require_brew_before_xcode(request.dry_run)
}

#[cfg(test)]
mod tests {
    use super::{
        XcodeEntry, arch_supported, brew_prerequisite_missing, compatible_xcodes,
        version_supported, xcode_prerequisite_missing,
    };

    #[test]
    fn fresh_mac_needs_clt_before_brew() {
        assert!(brew_prerequisite_missing(false, false));
        assert!(!brew_prerequisite_missing(true, false));
        assert!(!brew_prerequisite_missing(false, true));
    }

    #[test]
    fn fresh_mac_needs_brew_before_full_xcode() {
        assert!(xcode_prerequisite_missing(false, false));
        assert!(!xcode_prerequisite_missing(true, false));
        assert!(!xcode_prerequisite_missing(false, true));
    }

    #[test]
    fn macos_13_gets_max_xcode_15_2() {
        let list = compatible_xcodes(13, 7);
        assert_eq!(list.first().map(|o| o.version.as_str()), Some("15.2"));
        assert!(list.first().unwrap().recommended);
        assert!(!list.iter().any(|o| o.version.starts_with("16")));
    }

    #[test]
    fn macos_15_point_6_gets_xcode_26_3() {
        let list = compatible_xcodes(15, 6);
        assert_eq!(list.first().map(|o| o.version.as_str()), Some("26.3"));
        assert!(!list.iter().any(|o| o.version.starts_with("26.4")));
    }

    #[test]
    fn xcode_27_1_requires_macos_26_6() {
        assert!(!version_supported(26, 5, 26, 6));
        assert!(version_supported(26, 6, 26, 6));
    }

    #[test]
    fn macos_14_point_0_excludes_xcode_16_2() {
        assert!(!version_supported(14, 0, 14, 5));
        assert!(version_supported(14, 5, 14, 5));
        let list = compatible_xcodes(14, 0);
        assert_eq!(list.first().map(|o| o.version.as_str()), Some("15.4"));
    }

    #[test]
    fn macos_26_point_6_gets_xcode_27_2() {
        let list = compatible_xcodes(26, 6);
        assert_eq!(list.first().map(|o| o.version.as_str()), Some("27.2"));
    }

    #[test]
    fn apple_silicon_only_xip_is_not_offered_to_intel() {
        let entry = XcodeEntry {
            version: "26.6".to_string(),
            build: "17F113".to_string(),
            min_major: 26,
            min_minor: 2,
            download_url: String::new(),
            release_notes: String::new(),
            architectures: vec!["arm64".to_string()],
        };
        assert!(arch_supported(&entry, "arm64"));
        assert!(!arch_supported(&entry, "x86_64"));
    }
}
