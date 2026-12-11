//! Git 安装模块：系统准备层的最上层功能，与 Command Line Tools / Homebrew / Xcode 同级。
//!
//! - macOS：CLT 已自带 Apple Git；需要新版时走 `brew install git`，复用用户已选的
//!   Homebrew 国内镜像（bottle / API 域名）加速，不会绕过用户选择。
//! - Windows：从国内镜像（阿里云 npmmirror）下载 Git for Windows 安装包并静默安装；
//!   也支持 winget / Scoop / Chocolatey 三种包管理器方式。
//!
//! 版本列表每次进程启动动态读取 npmmirror 目录，失败时用内置表兜底；
//! 所有下载都提供多通道回退，全程考虑国内网络环境。

#![allow(dead_code, unused_imports)]

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use crate::utils::{self, is_dry_run};

/// 阿里云 npmmirror 的 Git for Windows 二进制镜像：目录 API 可列版本，exe 由 CDN 分发。
const NPMMIRROR_API: &str = "https://registry.npmmirror.com/-/binary/git-for-windows";
/// GitHub 官方 release（目录名与包名与 npmmirror 一致），走公开代理加速。
const GITHUB_RELEASES: &str = "https://github.com/git-for-windows/git/releases/download";
const GITHUB_PROXIES: [&str; 3] = [
    "https://ghfast.top",
    "https://gh-proxy.com",
    "https://ghproxy.net",
];
/// 页面最多保留的版本数。
const MAX_VERSIONS: usize = 6;
/// 版本目录本地缓存，网络不可用时仍可展示与安装。
const VERSION_CACHE: &str = "git-versions.json";

/// 内置兜底版本（网络不可用时至少可装一个核实过的稳定版）。
const FALLBACK_VERSIONS: [&str; 3] = [
    "v2.56.1.windows.2",
    "v2.56.0.windows.4",
    "v2.51.2.windows.1",
];

#[derive(Serialize, Clone)]
pub struct MethodInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub recommended: bool,
}

#[derive(Serialize, Clone)]
pub struct MirrorInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub recommended: bool,
}

#[derive(Serialize, Clone)]
pub struct VersionInfo {
    /// 镜像目录名，也是 GitHub release 的 tag，例如 v2.56.1.windows.2
    pub dir: String,
    /// 展示标签，例如 Git 2.56.1.2
    pub label: String,
}

#[derive(Serialize)]
pub struct StatusInfo {
    pub supported: bool,
    pub os: &'static str,
    pub git_installed: bool,
    pub git_version: String,
    pub install_methods: Vec<MethodInfo>,
    pub mirrors: Vec<MirrorInfo>,
    pub versions: Vec<VersionInfo>,
    pub version_data_source: &'static str,
    /// macOS 专用：brew 是否已就绪（brew 安装方式的前置依赖）。
    pub brew_installed: bool,
    /// macOS 专用：CLT 是否已就绪（提供系统自带 git）。
    pub clt_installed: bool,
    /// macOS 专用：当前系统属于 Homebrew Tier 3，brew install 会从源码编译，
    /// 国内镜像无法加速（需代理或升级系统）。前端据此展示醒目提示。
    pub brew_no_bottle: bool,
}

#[derive(Deserialize)]
pub struct GitInstallRequest {
    /// 安装方式：macOS 为 brew / clt；Windows 为 mirror / winget / scoop / choco
    pub method: String,
    /// 下载源（mirror 方式必填）：npmmirror / official
    #[serde(default)]
    pub mirror: Option<String>,
    /// 版本目录名（mirror 方式必填），例如 v2.56.1.windows.2
    #[serde(default)]
    pub version: Option<String>,
    /// macOS brew 方式必填：用户本次主动选择的 Homebrew 源 id（tuna/ustc/...）。
    /// 用于把 API/bottle 域名应用到本次任务进程，保证 brew install 走国内镜像。
    #[serde(default)]
    pub brew_source: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Serialize)]
pub struct GitPlan {
    pub description: String,
    pub features: Vec<String>,
    pub commands: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone)]
struct GitRelease {
    dir: String,
    label: String,
}

struct GitCatalog {
    releases: Vec<GitRelease>,
    source: &'static str,
}

static CATALOG: OnceLock<GitCatalog> = OnceLock::new();

fn is_windows() -> bool {
    cfg!(target_os = "windows")
}

#[derive(Clone, Copy)]
struct Mirror {
    id: &'static str,
    label: &'static str,
    description: &'static str,
    base: &'static str,
    recommended: bool,
}

const MIRRORS: [Mirror; 2] = [
    Mirror {
        id: "npmmirror",
        label: "阿里云 npmmirror（推荐）",
        description: "国内 CDN 分发，目录可列版本，下载速度最快",
        base: NPMMIRROR_API,
        recommended: true,
    },
    Mirror {
        id: "official",
        label: "GitHub 官方（代理加速）",
        description: "官方 release，经 ghfast / gh-proxy / ghproxy 依次尝试",
        base: GITHUB_RELEASES,
        recommended: false,
    },
];

fn find_mirror(id: &str) -> Option<&'static Mirror> {
    MIRRORS.iter().find(|m| m.id == id)
}

pub fn install_methods() -> Vec<MethodInfo> {
    if is_windows() {
        vec![
            MethodInfo {
                id: "mirror",
                label: "国内镜像下载（推荐）",
                description: "从 npmmirror 下载 Git for Windows 并静默安装，无需预装包管理器",
                recommended: true,
            },
            MethodInfo {
                id: "winget",
                label: "winget",
                description: "使用 Windows 应用安装程序，需要系统已内置 winget",
                recommended: false,
            },
            MethodInfo {
                id: "scoop",
                label: "Scoop",
                description: "需要已安装 Scoop",
                recommended: false,
            },
            MethodInfo {
                id: "choco",
                label: "Chocolatey",
                description: "需要已安装 Chocolatey",
                recommended: false,
            },
        ]
    } else {
        // macOS 13 及更早为 Homebrew Tier 3：不再提供 bottle，brew install 会回退到
        // 源码编译并直连 raw.githubusercontent.com，国内镜像无法加速。此时改为推荐
        // CLT 自带的 Apple Git，避免用户误以为选了国内镜像就能加速。
        if crate::platform::brew_lacks_bottle() {
            vec![
                MethodInfo {
                    id: "clt",
                    label: "系统自带（Command Line Tools，推荐）",
                    description: "CLT 已提供 Apple Git，无需联网下载；macOS 13 下 brew 无预编译包，此方式最稳",
                    recommended: true,
                },
                MethodInfo {
                    id: "brew",
                    label: "Homebrew（需代理，非推荐）",
                    description: "当前 macOS 无 bottle，会从源码编译并直连 GitHub，国内镜像无法加速",
                    recommended: false,
                },
            ]
        } else {
            vec![
                MethodInfo {
                    id: "brew",
                    label: "Homebrew（推荐）",
                    description: "brew install git，走已选的 brew 国内镜像加速 bottle 下载",
                    recommended: true,
                },
                MethodInfo {
                    id: "clt",
                    label: "系统自带（Command Line Tools）",
                    description: "CLT 已提供 Apple Git，无需额外安装；仅在缺失时提示安装 CLT",
                    recommended: false,
                },
            ]
        }
    }
}

pub fn mirrors() -> Vec<MirrorInfo> {
    MIRRORS
        .iter()
        .map(|m| MirrorInfo {
            id: m.id,
            label: m.label,
            description: m.description,
            recommended: m.recommended,
        })
        .collect()
}

fn git_version() -> String {
    #[cfg(target_os = "macos")]
    let result = Command::new("git").arg("--version").output();
    #[cfg(target_os = "windows")]
    let result = Command::new("git").arg("--version").output();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let result = Command::new("git").arg("--version").output();

    match result {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
        _ => String::new(),
    }
}

fn cache_path() -> Result<PathBuf> {
    Ok(utils::home_dir()?.join(".devkit").join(VERSION_CACHE))
}

fn fetch_bytes(url: &str, timeout: u32) -> Result<Vec<u8>> {
    let timeout = timeout.to_string();
    let output = Command::new("curl")
        .args([
            "-fsSL",
            "--connect-timeout",
            "5",
            "--max-time",
            &timeout,
            url,
        ])
        .output()
        .with_context(|| format!("调用 curl 失败：{url}"))?;
    if !output.status.success() {
        bail!("下载失败（curl 退出码 {:?}）：{url}", output.status.code());
    }
    Ok(output.stdout)
}

fn parse_versions(bytes: &[u8]) -> Result<Vec<GitRelease>> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).context("版本目录不是合法 JSON")?;
    let items = value
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("版本目录顶层不是数组"))?;
    let mut seen = HashSet::new();
    let mut releases = Vec::new();
    for item in items {
        let Some(name) = item["name"].as_str() else {
            continue;
        };
        let dir = name.trim_end_matches('/');
        // 只保留正式版：形如 v2.56.1.windows.2，排除 rc / beta。
        if !dir.starts_with("v")
            || !dir.contains(".windows.")
            || dir.contains("rc")
            || dir.contains("beta")
        {
            continue;
        }
        if !seen.insert(dir.to_string()) {
            continue;
        }
        releases.push(GitRelease {
            dir: dir.to_string(),
            label: version_label(dir),
        });
    }
    // npmmirror 目录按字母序返回（v2.14 排在 v2.56 之前），必须按版本号降序，只保留最新若干个。
    releases.sort_by_key(|a| std::cmp::Reverse(version_key(&a.dir)));
    releases.truncate(MAX_VERSIONS);
    Ok(releases)
}

/// 把 v2.56.1.windows.2 解析成可比较的 (2, 56, 1, 2)，用于按版本降序排列。
fn version_key(dir: &str) -> (u64, u64, u64, u64) {
    let rest = dir.trim_start_matches('v');
    let (version, build) = rest.split_once(".windows.").unwrap_or((rest, "0"));
    let mut parts = version.split('.');
    let mut get = || parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    (get(), get(), get(), build.parse().unwrap_or(0))
}

/// 目录名 v2.56.1.windows.2 -> 展示标签 Git 2.56.1.2
fn version_label(dir: &str) -> String {
    let rest = dir.trim_start_matches('v');
    if let Some((version, build)) = rest.split_once(".windows.") {
        format!("Git {version}.{build}")
    } else {
        format!("Git {rest}")
    }
}

/// 由版本目录名推导 64 位安装包文件名（plan / 兜底用；真实文件名在 install 时动态解析）。
fn inferred_exe(dir: &str) -> String {
    let rest = dir.trim_start_matches('v');
    if let Some((version, build)) = rest.split_once(".windows.") {
        format!("Git-{version}.{build}-64-bit.exe")
    } else {
        format!("Git-{rest}-64-bit.exe")
    }
}

fn load_catalog() -> GitCatalog {
    match fetch_bytes(&format!("{NPMMIRROR_API}/"), 12) {
        Ok(bytes) => match parse_versions(&bytes) {
            Ok(releases) if !releases.is_empty() => {
                if let Ok(path) = cache_path()
                    && let Some(parent) = path.parent()
                    && fs::create_dir_all(parent).is_ok()
                {
                    let _ = fs::write(&path, &bytes);
                }
                return GitCatalog {
                    releases,
                    source: "npmmirror（实时）",
                };
            }
            Ok(_) => utils::warn("Git 版本目录中没有正式版条目，改用本地数据"),
            Err(error) => utils::warn(&format!("Git 版本目录解析失败：{error:#}")),
        },
        Err(error) => utils::warn(&format!("读取 Git 版本目录失败：{error:#}")),
    }

    if let Ok(path) = cache_path()
        && let Ok(bytes) = fs::read(&path)
        && let Ok(releases) = parse_versions(&bytes)
        && !releases.is_empty()
    {
        return GitCatalog {
            releases,
            source: "npmmirror（本地缓存）",
        };
    }

    GitCatalog {
        releases: FALLBACK_VERSIONS
            .iter()
            .map(|dir| GitRelease {
                dir: dir.to_string(),
                label: version_label(dir),
            })
            .collect(),
        source: "内置版本表（数据源不可用）",
    }
}

pub fn warm_catalog() {
    let _ = catalog();
}

fn catalog() -> &'static GitCatalog {
    CATALOG.get_or_init(load_catalog)
}

/// 动态解析指定版本目录下真实的 64 位安装包文件名。
/// 不同版本命名不一致（如 Git-2.56.1.2-64-bit.exe 与 Git-2.51.2-64-bit.exe），
/// 因此以镜像目录清单为准；失败时回退到推导名。
fn resolve_exe(dir: &str) -> String {
    let url = format!("{NPMMIRROR_API}/{dir}/");
    if let Ok(bytes) = fetch_bytes(&url, 10)
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && let Some(items) = value.as_array()
    {
        for item in items {
            if let Some(name) = item["name"].as_str()
                && name.starts_with("Git-")
                && name.ends_with("-64-bit.exe")
                && !name.contains("arm64")
            {
                return name.to_string();
            }
        }
    }
    inferred_exe(dir)
}

/// 构造某版本的下载候选地址：用户所选源优先，随后是其他镜像与官方代理。
fn download_urls(mirror_id: &str, dir: &str, exe: &str) -> Vec<String> {
    let primary = find_mirror(mirror_id).unwrap_or(&MIRRORS[0]);
    let mut urls = vec![format!("{}/{dir}/{exe}", primary.base)];
    if primary.id != "npmmirror" {
        urls.push(format!("{NPMMIRROR_API}/{dir}/{exe}"));
    }
    if primary.id != "official" {
        for proxy in GITHUB_PROXIES {
            urls.push(format!(
                "{}/{GITHUB_RELEASES}/{dir}/{exe}",
                proxy.trim_end_matches('/')
            ));
        }
        urls.push(format!("{GITHUB_RELEASES}/{dir}/{exe}"));
    }
    urls
}

pub fn status_info() -> StatusInfo {
    let mac = crate::platform::mac_info();
    let cat = catalog();
    StatusInfo {
        supported: true,
        os: crate::platform::current_os(),
        git_installed: utils::command_exists("git"),
        git_version: git_version(),
        install_methods: install_methods(),
        mirrors: mirrors(),
        versions: cat
            .releases
            .iter()
            .map(|r| VersionInfo {
                dir: r.dir.clone(),
                label: r.label.clone(),
            })
            .collect(),
        version_data_source: cat.source,
        brew_installed: mac.as_ref().map(|m| m.brew_installed).unwrap_or(false),
        clt_installed: mac.as_ref().map(|m| m.clt_installed).unwrap_or(false),
        brew_no_bottle: crate::platform::brew_lacks_bottle(),
    }
}

fn method_valid(method: &str) -> bool {
    if is_windows() {
        ["mirror", "winget", "scoop", "choco"].contains(&method)
    } else {
        ["brew", "clt"].contains(&method)
    }
}

fn validate_request(request: &GitInstallRequest) -> Result<()> {
    if !method_valid(&request.method) {
        bail!(
            "未知或当前平台不支持的安装方式：{}（macOS: brew/clt；Windows: mirror/winget/scoop/choco）",
            request.method
        );
    }
    if request.method == "mirror" {
        let mirror = request
            .mirror
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("请先主动选择 Git 下载镜像源"))?;
        if find_mirror(mirror).is_none() {
            bail!("未知的 Git 下载源：{mirror}");
        }
        let version = request
            .version
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("请选择要安装的 Git 版本"))?;
        let known = catalog().releases.iter().any(|r| r.dir == version)
            || FALLBACK_VERSIONS.contains(&version);
        if !known {
            bail!("未知或不受支持的 Git 版本：{version}");
        }
    }
    Ok(())
}

pub fn plan(request: &GitInstallRequest) -> Result<GitPlan> {
    validate_request(request)?;

    if !is_windows() {
        return match request.method.as_str() {
            "brew" => {
                if crate::platform::brew_lacks_bottle() {
                    // macOS 13 Tier 3：必须如实告知镜像无效，避免用户干等超时。
                    Ok(GitPlan {
                        description: "通过 Homebrew 安装新版 Git（当前系统无预编译包）".to_string(),
                        features: vec![
                            "当前 macOS 属于 Homebrew Tier 3，官方不再为该系统构建 bottle"
                                .to_string(),
                            "brew install git 会回退到源码编译，需下载 git/pcre2/cmake/json-c/pkgconf 的 formula 与源码"
                                .to_string(),
                            "formulae 从 raw.githubusercontent.com 拉取，HOMEBREW_API_DOMAIN / BOTTLE_DOMAIN 均无法加速这一步"
                                .to_string(),
                            "国内镜像已配置也不会生效，需依赖可用的网络代理才能下载"
                                .to_string(),
                        ],
                        commands: vec![
                            "# 前置：系统准备中已完成 Command Line Tools 与 Homebrew".to_string(),
                            "# 若已配置代理，请确认 HTTPS_PROXY 指向可用的本地端口（如 7890）".to_string(),
                            "brew install git".to_string(),
                            "git --version".to_string(),
                        ],
                        warnings: vec![
                            "当前 macOS 太旧，brew 走源码编译且直连 GitHub，国内镜像无法加速；代理不可用时必然超时失败。"
                                .to_string(),
                            "建议改用「系统自带（CLT）」方式（系统已有 Apple Git），或升级到 macOS 14+ 后再用 brew。"
                                .to_string(),
                            "如确实要装新版且已有代理，先执行 export HTTPS_PROXY=http://127.0.0.1:<你的端口>。"
                                .to_string(),
                        ],
                    })
                } else {
                    Ok(GitPlan {
                        description: "通过 Homebrew 安装新版 Git（复用已选的 brew 国内镜像）"
                            .to_string(),
                        features: vec![
                            "brew install git，bottle 从用户已选的国内镜像下载，不覆盖既有选择"
                                .to_string(),
                            "安装后自动把 brew 的 bin 目录加入 PATH，git 指向 Homebrew 版本"
                                .to_string(),
                            "CLT 自带的 Apple Git 可继续使用，两者互不冲突".to_string(),
                        ],
                        commands: vec![
                            "# 前置：系统准备中已完成 Command Line Tools 与 Homebrew".to_string(),
                            "brew install git".to_string(),
                            "git --version".to_string(),
                        ],
                        warnings: vec![
                            "brew 安装方式依赖 Homebrew：新电脑请先在系统准备中安装 CLT 与 Homebrew。"
                                .to_string(),
                        ],
                    })
                }
            }
            _ => Ok(GitPlan {
                description: "使用系统自带的 Apple Git（Command Line Tools）".to_string(),
                features: vec![
                    "Command Line Tools 已提供 git，无需额外安装".to_string(),
                    "若尚未安装 CLT，请在系统准备中先完成 CLT 安装".to_string(),
                ],
                commands: vec!["git --version".to_string()],
                warnings: vec![],
            }),
        };
    }

    // Windows
    match request.method.as_str() {
        "mirror" => {
            let mirror = request.mirror.as_deref().unwrap_or("npmmirror");
            let dir = request.version.as_deref().unwrap_or_default();
            let exe = resolve_exe(dir);
            let urls = download_urls(mirror, dir, &exe);
            let mut features = vec![
                format!(
                    "从 {} 下载 Git for Windows 安装包（{})",
                    find_mirror(mirror).map(|m| m.label).unwrap_or(mirror),
                    version_label(dir)
                ),
                "多通道回退：所选源优先，失败后依次尝试其他国内镜像与 GitHub 代理".to_string(),
                "静默安装（/VERYSILENT），自动把 git 加入系统 PATH".to_string(),
            ];
            features.push(format!("文件清单：{NPMMIRROR_API}/{dir}/"));
            Ok(GitPlan {
                description: format!("从国内镜像下载并安装 Git for Windows {}", version_label(dir)),
                features,
                commands: vec![
                    format!("# 候选下载地址（依次尝试）：\n#   {}", urls.join("\n#   ")),
                    format!("curl -fL -o git-installer.exe {}", urls.first().cloned().unwrap_or_default()),
                    "git-installer.exe /VERYSILENT /NORESTART /SP- /SUPPRESSMSGBOXES /CLOSEAPPLICATIONS /NOCANCEL".to_string(),
                    "git --version".to_string(),
                ],
                warnings: vec![
                    "静默安装可能需要管理员权限；若失败，可按预览命令在终端以管理员身份执行。"
                        .to_string(),
                    "安装完成后需重新打开终端，git 才会出现在新的 PATH 中。".to_string(),
                ],
            })
        }
        manager => {
            let (cmd, package) = match manager {
                "winget" => (
                    "winget install --id Git.Git --exact --accept-package-agreements --accept-source-agreements --silent",
                    "Git.Git",
                ),
                "scoop" => ("scoop install git", "git"),
                _ => ("choco install git.install -y", "git.install"),
            };
            Ok(GitPlan {
                description: format!("使用 {} 安装 Git", manager),
                features: vec![
                    format!("通过已安装的 {} 安装 Git（{package}）", manager),
                    "安装后自动配置 PATH".to_string(),
                ],
                commands: vec![cmd.to_string(), "git --version".to_string()],
                warnings: if manager != "winget" {
                    vec![format!(
                        "{} 需要先安装：可在系统准备中完成，或按预览命令自行安装。",
                        manager
                    )]
                } else {
                    vec![]
                },
            })
        }
    }
}

fn require_brew(dry_run: bool) -> Result<()> {
    if dry_run {
        return Ok(());
    }
    let mac = crate::platform::mac_info();
    if mac.map(|m| m.brew_installed).unwrap_or(false) {
        return Ok(());
    }
    bail!("brew 安装 Git 需要先完成 Homebrew：请在系统准备中安装 Command Line Tools 与 Homebrew")
}

fn require_manager(command: &str, label: &str, dry_run: bool) -> Result<()> {
    if dry_run {
        return Ok(());
    }
    if utils::command_exists(command) {
        return Ok(());
    }
    bail!("未检测到 {label}，请先在系统中安装 {label}，或改用“国内镜像下载”方式")
}

pub fn validate_install(request: &GitInstallRequest) -> Result<()> {
    plan(request)?;
    // brew 方式必须显式携带用户所选源，与其他语言通过 brew 安装的行为一致，
    // 不推断默认值，避免切源选择被静默忽略。
    if !is_windows() && request.method == "brew" && request.brew_source.is_none() {
        bail!("未提供 Homebrew 源，请在页面选择国内/海外源后重试");
    }
    match request.method.as_str() {
        "brew" => require_brew(request.dry_run),
        "winget" => require_manager("winget", "winget", request.dry_run),
        "scoop" => require_manager("scoop", "Scoop", request.dry_run),
        "choco" => require_manager("choco", "Chocolatey", request.dry_run),
        _ => Ok(()),
    }
}

pub fn install(request: &GitInstallRequest) -> Result<()> {
    validate_install(request)?;
    let dry = request.dry_run;

    if !is_windows() {
        match request.method.as_str() {
            "brew" => {
                // 应用用户本次主动选择的 Homebrew 源，使 API/bottle 域名在本次任务进程生效。
                // 与其他语言（node/go/...）通过 brew 安装时保持一致，不推断默认值。
                crate::brew_source::use_selected(
                    request
                        .brew_source
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("未提供 Homebrew 源，已中止安装"))?,
                )?;
                utils::step("通过 Homebrew 安装新版 Git");
                if crate::platform::brew_lacks_bottle() {
                    utils::warn(
                        "当前 macOS 无预编译 bottle：API/镜像已生效，但源码编译的 formula 仍从 GitHub 拉取，需可用代理",
                    );
                }
                utils::run_command("brew", &["install", "git"])?;
                if !dry {
                    let mac = crate::platform::mac_info();
                    if let Some(prefix) = mac.map(|m| m.brew_prefix) {
                        utils::prepend_path(Path::new(&format!("{prefix}/bin")));
                    }
                }
                utils::run_command_checked("git", &["--version"]);
                utils::success("Git（Homebrew）安装完成");
            }
            _ => {
                utils::step("检查系统自带的 Git（Command Line Tools）");
                if utils::command_exists("git") {
                    let version = git_version();
                    utils::info(&format!(
                        "系统已自带 Git：{}",
                        if version.is_empty() {
                            "版本未知"
                        } else {
                            &version
                        }
                    ));
                } else {
                    utils::warn("未检测到 git，请先在系统准备中安装 Command Line Tools");
                }
            }
        }
        return Ok(());
    }

    match request.method.as_str() {
        "mirror" => {
            let mirror = request.mirror.as_deref().unwrap_or("npmmirror");
            let dir = request.version.as_deref().unwrap_or_default();
            let exe = resolve_exe(dir);
            let urls = download_urls(mirror, dir, &exe);
            let installer = if dry {
                PathBuf::from("git-installer.exe")
            } else {
                utils::temp_path("git-installer.exe")
            };
            utils::step(&format!(
                "下载 Git for Windows {}（{}）",
                version_label(dir),
                find_mirror(mirror).map(|m| m.label).unwrap_or(mirror)
            ));
            let used = utils::download_file_with_fallback(&urls, &installer)?;
            utils::info(&format!("安装包下载完成，使用通道：{used}"));
            utils::step("静默安装 Git for Windows");
            let installer_path = installer.to_string_lossy().to_string();
            utils::run_command(
                &installer_path,
                &[
                    "/VERYSILENT",
                    "/NORESTART",
                    "/SP-",
                    "/SUPPRESSMSGBOXES",
                    "/CLOSEAPPLICATIONS",
                    "/NOCANCEL",
                ],
            )?;
            if !dry {
                // Git 默认安装到 Program Files，加入当前进程 PATH 以便后续步骤可用。
                utils::prepend_path(Path::new(r"C:\Program Files\Git\cmd"));
                utils::prepend_path(Path::new(r"C:\Program Files\Git\bin"));
            }
            utils::run_command_checked("git", &["--version"]);
            utils::success("Git for Windows 安装完成（重新打开终端后 PATH 生效）");
        }
        "winget" => {
            utils::step("通过 winget 安装 Git");
            utils::run_command(
                "winget",
                &[
                    "install",
                    "--id",
                    "Git.Git",
                    "--exact",
                    "--accept-package-agreements",
                    "--accept-source-agreements",
                    "--silent",
                ],
            )?;
            utils::success("Git（winget）安装完成");
        }
        "scoop" => {
            utils::step("通过 Scoop 安装 Git");
            utils::run_command("scoop", &["install", "git"])?;
            utils::success("Git（Scoop）安装完成");
        }
        "choco" => {
            utils::step("通过 Chocolatey 安装 Git");
            utils::run_command("choco", &["install", "git.install", "-y"])?;
            utils::success("Git（Chocolatey）安装完成");
        }
        _ => bail!("未知的安装方式：{}", request.method),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        FALLBACK_VERSIONS, GitInstallRequest, find_mirror, inferred_exe, install_methods,
        is_windows, parse_versions, plan, version_key, version_label,
    };

    #[test]
    fn version_label_formats_four_part() {
        assert_eq!(version_label("v2.56.1.windows.2"), "Git 2.56.1.2");
        assert_eq!(version_label("v2.51.2.windows.1"), "Git 2.51.2.1");
    }

    #[test]
    fn inferred_exe_matches_mirror_naming() {
        assert_eq!(inferred_exe("v2.56.1.windows.2"), "Git-2.56.1.2-64-bit.exe");
        assert_eq!(inferred_exe("v2.51.2.windows.1"), "Git-2.51.2.1-64-bit.exe");
    }

    #[test]
    fn parser_keeps_only_stable_windows_versions() {
        let payload = br#"[{"name":"v2.56.1.windows.2/"},{"name":"v2.98.0-rc1.windows.1/"},{"name":"v2.56.0.windows.4/"},{"name":"other/"}]"#;
        let releases = parse_versions(payload).unwrap();
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].dir, "v2.56.1.windows.2");
        assert_eq!(releases[1].dir, "v2.56.0.windows.4");
    }

    #[test]
    fn parser_sorts_alphabetical_catalog_by_version_desc() {
        // npmmirror 按字母序返回：v2.14 在 v2.56 之前；必须把新版本排到前面。
        let payload = br#"[{"name":"v2.14.4.windows.8/"},{"name":"v2.56.1.windows.2/"},{"name":"v2.40.0.windows.1/"}]"#;
        let releases = parse_versions(payload).unwrap();
        assert_eq!(releases[0].dir, "v2.56.1.windows.2");
        assert_eq!(releases[1].dir, "v2.40.0.windows.1");
        assert_eq!(releases[2].dir, "v2.14.4.windows.8");
    }

    #[test]
    fn version_key_orders_build_numbers() {
        assert!(version_key("v2.56.1.windows.2") > version_key("v2.56.1.windows.1"));
        assert!(version_key("v2.56.1.windows.2") > version_key("v2.14.4.windows.8"));
    }

    #[test]
    fn npmmirror_is_recommended_and_github_is_available() {
        let npm = find_mirror("npmmirror").unwrap();
        assert!(npm.recommended);
        assert!(find_mirror("official").is_some());
        assert!(find_mirror("tuna").is_none());
    }

    #[test]
    fn fallback_versions_are_non_empty() {
        assert!(!FALLBACK_VERSIONS.is_empty());
        assert!(FALLBACK_VERSIONS.iter().all(|v| v.starts_with("v")));
    }

    #[test]
    fn methods_match_platform() {
        let methods = install_methods();
        if is_windows() {
            assert_eq!(methods[0].id, "mirror");
            assert!(methods.iter().any(|m| m.id == "winget"));
        } else {
            assert!(methods.iter().any(|m| m.id == "brew"));
            assert!(methods.iter().any(|m| m.id == "clt"));
            // 恰好一个推荐项：Tier 3 推荐 CLT，其余推荐 brew。
            assert_eq!(methods.iter().filter(|m| m.recommended).count(), 1);
            let recommended = methods.iter().find(|m| m.recommended).unwrap();
            if crate::platform::brew_lacks_bottle() {
                assert_eq!(recommended.id, "clt");
            } else {
                assert_eq!(recommended.id, "brew");
            }
        }
    }

    #[test]
    fn brew_plan_warns_about_source_build_on_tier3() {
        if is_windows() || !crate::platform::brew_lacks_bottle() {
            return;
        }
        let request = GitInstallRequest {
            method: "brew".to_string(),
            mirror: None,
            version: None,
            brew_source: Some("tuna".to_string()),
            dry_run: true,
        };
        let plan = plan(&request).unwrap();
        let joined = format!("{}{}", plan.description, plan.warnings.join(""));
        assert!(joined.contains("源码编译"), "应提示会从源码编译: {joined}");
        assert!(
            plan.warnings.iter().any(|w| w.contains("国内镜像无法加速")),
            "应提示镜像无效: {:?}",
            plan.warnings
        );
        assert!(
            plan.warnings.iter().any(|w| w.contains("CLT")),
            "应给出 CLT 替代建议: {:?}",
            plan.warnings
        );
    }
}
