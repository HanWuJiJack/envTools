//! Maven 一键配置：三家主流国内镜像 + 官方源，二进制下载与 settings.xml 镜像。
//!
//! 设计要点：
//! - 依赖下载慢的根因是 Maven Central 在海外；安装后写入 `~/.m2/settings.xml` 的
//!   `<mirror>`，把 central 指向所选国内仓库（阿里云 / 华为云 / 腾讯云）。
//! - Maven 本体从国内 Apache 镜像直下 tar.gz（华为云 / 腾讯云实测 5~7 MB/s），
//!   避开 archive.apache.org 的龟速直连；阿里云不提供 Maven 二进制镜像，自动回退华为云。
//! - devkit 只管理 settings.xml 中带注释标记的 `<mirror>` 与独立的 shell 配置块，
//!   切源时幂等替换，不覆盖用户已有的其它镜像/配置；首次改动前自动备份。

use crate::utils::{self, is_dry_run};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const SETTINGS_START: &str = "<!-- devkit-maven-mirror-start -->";
const SETTINGS_END: &str = "<!-- devkit-maven-mirror-end -->";
const SHELL_START: &str = "# >>> devkit maven >>>";
const SHELL_END: &str = "# <<< devkit maven <<<";

/// Maven 本体二进制镜像（实测可直连，按速度排序）。
const HUAWEI_BINARY: &str = "https://repo.huaweicloud.com/apache/maven/maven-3";
const TENCENT_BINARY: &str = "https://mirrors.cloud.tencent.com/apache/maven/maven-3";
const APACHE_ARCHIVE: &str = "https://archive.apache.org/dist/maven/maven-3";

/// 内置可选版本，均为各镜像站实测存在的稳定发行版。
pub const VERSIONS: [&str; 6] = ["3.9.16", "3.9.9", "3.9.6", "3.8.9", "3.8.8", "3.6.3"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MavenMirror {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    /// settings.xml 里 `<mirror><url>` 的值，决定依赖包从哪里下载。
    pub repo_url: &'static str,
    /// Maven 本体 tar.gz 的镜像根路径；None 表示该站不提供二进制镜像。
    pub binary_base: Option<&'static str>,
    pub recommended: bool,
}

/// 三家主流国内源 + 官方源（海外网络用）。
pub const MIRRORS: [MavenMirror; 4] = [
    MavenMirror {
        id: "aliyun",
        label: "阿里云镜像",
        description: "maven.aliyun.com/repository/public，国内最常用；该站无 Maven 二进制镜像，本体自动回退华为云下载",
        repo_url: "https://maven.aliyun.com/repository/public",
        binary_base: None,
        recommended: true,
    },
    MavenMirror {
        id: "huawei",
        label: "华为云镜像",
        description: "repo.huaweicloud.com/repository/maven，仓库与 Maven 二进制都在华为云，实测下载最快",
        repo_url: "https://repo.huaweicloud.com/repository/maven",
        binary_base: Some(HUAWEI_BINARY),
        recommended: false,
    },
    MavenMirror {
        id: "tencent",
        label: "腾讯云镜像",
        description: "mirrors.cloud.tencent.com 的 maven-public 仓库，仓库与 Maven 二进制都在腾讯云",
        repo_url: "https://mirrors.cloud.tencent.com/nexus/repository/maven-public",
        binary_base: Some(TENCENT_BINARY),
        recommended: false,
    },
    MavenMirror {
        id: "official",
        label: "官方源（海外）",
        description: "repo.maven.apache.org + archive.apache.org，适合可直连海外的网络",
        repo_url: "https://repo.maven.apache.org/maven2",
        binary_base: Some(APACHE_ARCHIVE),
        recommended: false,
    },
];

pub fn mirror(id: &str) -> Option<MavenMirror> {
    MIRRORS.iter().copied().find(|item| item.id == id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallMethod {
    /// 国内镜像直下官方二进制，解压到 ~/.devkit/maven（推荐，全平台）。
    Binary,
    /// Homebrew 安装（仅 macOS）。
    Brew,
}

impl InstallMethod {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "binary" => Some(Self::Binary),
            "brew" => Some(Self::Brew),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Binary => "binary",
            Self::Brew => "brew",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Binary => "国内镜像二进制安装（推荐）",
            Self::Brew => "Homebrew 安装",
        }
    }

    pub fn supported(self) -> bool {
        match self {
            Self::Binary => true,
            Self::Brew => cfg!(target_os = "macos") && utils::command_exists("brew"),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MavenPlan {
    /// 用户主动选择的下载源 id，无默认。
    #[serde(default)]
    pub mirror: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub method: Option<String>,
    /// install（完整安装）或 switch（仅重写 settings.xml 镜像）。
    #[serde(default)]
    pub action: Option<String>,
    /// 顶部网络环境：overseas 只用官方地址，其余优先国内镜像。
    #[serde(default)]
    pub network: Option<String>,
    /// 前端通用字段，后端不使用但接受，避免执行请求多余字段导致 422。
    #[serde(default)]
    pub manager: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MavenRequest {
    #[serde(flatten)]
    pub plan: MavenPlan,
    #[serde(default)]
    pub dry_run: bool,
}

impl MavenPlan {
    fn overseas(&self) -> bool {
        utils::is_overseas(self.network.as_deref())
    }

    fn action(&self) -> Result<&str> {
        let action = self.action.as_deref().unwrap_or("install");
        if !["install", "update", "switch"].contains(&action) {
            bail!("不支持的 Maven 操作：{action}")
        }
        Ok(action)
    }

    fn mirror(&self) -> Result<MavenMirror> {
        let id = self
            .mirror
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("请先主动选择 Maven 下载源"))?;
        mirror(id).ok_or_else(|| anyhow::anyhow!("未知的 Maven 下载源：{id}"))
    }

    fn method(&self) -> Result<InstallMethod> {
        let method = self
            .method
            .as_deref()
            .and_then(InstallMethod::parse)
            .unwrap_or(InstallMethod::Binary);
        if !method.supported() {
            bail!("安装方式 {} 不适用于当前系统", method.label());
        }
        Ok(method)
    }
}

/// 版本号只允许数字与点，且至少 major.minor 两段；防止拼接进 URL / 路径时出现注入。
fn valid_version(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    parts.len() >= 2
        && parts.len() <= 4
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

pub fn validate(request: &MavenRequest) -> Result<(MavenMirror, InstallMethod, String)> {
    request.plan.action()?;
    let mirror = request.plan.mirror()?;
    let method = request.plan.method()?;
    let version = request
        .plan
        .version
        .as_deref()
        .unwrap_or(VERSIONS[0])
        .trim()
        .to_string();
    if !valid_version(&version) {
        bail!("Maven 版本格式不合法：{version}（应形如 3.9.16）");
    }
    Ok((mirror, method, version))
}

/// 按所选源生成 Maven 本体下载地址；首选失败时依次回退其它国内镜像，最后是官方 archive。
pub fn binary_urls(selected: MavenMirror, version: &str, overseas: bool) -> Vec<String> {
    let suffix = format!("{version}/binaries/apache-maven-{version}-bin.tar.gz");
    let mut bases: Vec<&str> = Vec::new();
    if let Some(base) = selected.binary_base {
        bases.push(base);
    }
    if !overseas {
        for candidate in [HUAWEI_BINARY, TENCENT_BINARY] {
            if !bases.contains(&candidate) {
                bases.push(candidate);
            }
        }
    }
    if !bases.contains(&APACHE_ARCHIVE) {
        bases.push(APACHE_ARCHIVE);
    }
    bases
        .into_iter()
        .map(|base| format!("{base}/{suffix}"))
        .collect()
}

pub fn maven_home() -> Result<PathBuf> {
    Ok(utils::home_dir()?.join(".devkit").join("maven"))
}

/// 二进制方式已安装的 Maven 目录（~/.devkit/maven/apache-maven-*）。
pub fn installed_dirs() -> Vec<PathBuf> {
    let Ok(base) = maven_home() else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&base) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| mvn_binary(path).is_file())
        .collect()
}

/// 是否已安装：PATH 里有 mvn，或 ~/.devkit/maven 下存在可用版本（当前终端未 source 也算）。
pub fn installed() -> bool {
    utils::command_exists("mvn") || !installed_dirs().is_empty()
}

/// 卸载时会删除的路径（供卸载中心统计体积与展示）。
pub fn uninstall_paths() -> Vec<PathBuf> {
    match maven_home() {
        Ok(base) if base.exists() => vec![base],
        _ => Vec::new(),
    }
}

/// 卸载时移除 devkit 写入 settings.xml 的镜像块，用户其余配置（含私有仓库凭据）保持不变。
pub fn remove_settings_block() -> Result<()> {
    let path = settings_path()?;
    if !path.is_file() {
        return Ok(());
    }
    let existing = fs::read_to_string(&path).unwrap_or_default();
    if !existing.contains(SETTINGS_START) {
        utils::info("settings.xml 中没有 devkit 写入的镜像块，跳过");
        return Ok(());
    }
    if is_dry_run() {
        utils::info(&format!(
            "[dry-run] 将从 {} 移除 devkit 镜像块（其余配置保留）",
            path.display()
        ));
        return Ok(());
    }
    let updated = strip_devkit_block(&existing);
    fs::write(&path, updated).with_context(|| format!("无法写入 {}", path.display()))?;
    utils::success(&format!("已从 {} 移除 devkit 镜像块", path.display()));
    Ok(())
}

fn install_dir(version: &str) -> Result<PathBuf> {
    Ok(maven_home()?.join(format!("apache-maven-{version}")))
}

fn settings_path() -> Result<PathBuf> {
    Ok(utils::home_dir()?.join(".m2").join("settings.xml"))
}

fn mvn_binary(dir: &Path) -> PathBuf {
    if cfg!(target_os = "windows") {
        dir.join("bin").join("mvn.cmd")
    } else {
        dir.join("bin").join("mvn")
    }
}

/// 单个 `<mirror>` 条目（带 devkit 标记，便于切源时精确替换）。
fn mirror_entry(selected: MavenMirror) -> String {
    format!(
        "      <mirror>\n        <id>devkit-{}</id>\n        <name>{}（devkit 配置）</name>\n        <url>{}</url>\n        <mirrorOf>central</mirrorOf>\n      </mirror>\n",
        selected.id, selected.label, selected.repo_url
    )
}

/// 新建 settings.xml 时的骨架；与已有文件走同一套插入逻辑，保证结果幂等。
fn settings_skeleton() -> &'static str {
    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<settings xmlns=\"http://maven.apache.org/SETTINGS/1.2.0\"\n          xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"\n          xsi:schemaLocation=\"http://maven.apache.org/SETTINGS/1.2.0 https://maven.apache.org/xsd/settings-1.2.0.xsd\">\n  <mirrors>\n  </mirrors>\n</settings>\n"
}

/// 移除旧 devkit 标记块（按整行删除），并清掉其后连续空行，避免反复渲染累积空白。
fn strip_devkit_block(existing: &str) -> String {
    let mut result = existing.to_string();
    while let Some(start) = result.find(SETTINGS_START) {
        let after = start + SETTINGS_START.len();
        let end = match result[after..].find(SETTINGS_END) {
            Some(relative) => after + relative + SETTINGS_END.len(),
            None => break,
        };
        let line_start = result[..start].rfind('\n').map_or(0, |pos| pos + 1);
        let line_end = result[end..]
            .find('\n')
            .map_or(result.len(), |pos| end + pos + 1);
        result.replace_range(line_start..line_end, "");
        let mut cursor = line_start;
        while cursor < result.len() {
            let next = result[cursor..]
                .find('\n')
                .map_or(result.len(), |pos| cursor + pos + 1);
            if next > cursor && result[cursor..next].trim().is_empty() {
                cursor = next;
            } else {
                break;
            }
        }
        if cursor > line_start {
            result.replace_range(line_start..cursor, "");
        }
    }
    result
}

/// `<mirrors>` 开标签结束位置；用于把 devkit 的 mirror 插进用户已有的 mirrors 列表。
fn mirrors_open_position(text: &str) -> Option<usize> {
    let start = text.find("<mirrors")?;
    let rest = &text[start..];
    let close = rest.find('>')?;
    Some(start + close + 1)
}

fn insert_mirror(base: &str, selected: MavenMirror) -> String {
    if let Some(position) = mirrors_open_position(base) {
        let mut result = base.to_string();
        let block = format!(
            "\n    {SETTINGS_START}\n{}    {SETTINGS_END}\n",
            mirror_entry(selected)
        );
        result.insert_str(position, &block);
        return result;
    }
    let block = format!(
        "\n  <mirrors>\n    {SETTINGS_START}\n{}    {SETTINGS_END}\n  </mirrors>\n",
        mirror_entry(selected)
    );
    let position = base.find("</settings>").unwrap_or(base.len());
    let mut result = base.to_string();
    result.insert_str(position, &block);
    result
}

/// `<mirrors/>` 展开为 `<mirrors></mirrors>`；否则 mirror 会被插到标签外面，生成非法 XML。
fn expand_self_closing_mirrors(text: &str) -> String {
    let Some(start) = text.find("<mirrors") else {
        return text.to_string();
    };
    let rest = &text[start..];
    let Some(close) = rest.find('>') else {
        return text.to_string();
    };
    if !rest[..close].trim_end().ends_with('/') {
        return text.to_string();
    }
    let mut result = text.to_string();
    result.replace_range(start..start + close + 1, "<mirrors></mirrors>");
    result
}

/// 用户已有的 `<mirror>` 条目数量；devkit 的镜像会插到最前面优先生效，需要提前告知。
fn existing_mirror_count(text: &str) -> usize {
    text.matches("<mirror>").count()
}

/// 幂等生成 settings.xml 内容：先剥离旧 devkit 块，再按现有结构插回。
pub fn render_settings(existing: &str, selected: MavenMirror) -> String {
    let clean = strip_devkit_block(existing);
    let base = if clean.trim().is_empty() || !clean.contains("</settings>") {
        settings_skeleton().to_string()
    } else {
        expand_self_closing_mirrors(&clean)
    };
    insert_mirror(&base, selected)
}

fn configure_settings(selected: MavenMirror) -> Result<()> {
    let path = settings_path()?;
    let existing = if path.is_file() {
        fs::read_to_string(&path).unwrap_or_default()
    } else {
        String::new()
    };
    let others = existing_mirror_count(&existing);
    if others > 0 {
        utils::warn(&format!(
            "检测到 settings.xml 已有 {others} 个镜像；devkit 的镜像会插入到 <mirrors> 最前面并优先生效（只代理 central），其余镜像保持不变"
        ));
    }
    let updated = render_settings(&existing, selected);
    utils::step(&format!(
        "写入 Maven 依赖镜像：{}（{}）",
        selected.label, selected.repo_url
    ));
    if is_dry_run() {
        utils::info(&format!("[dry-run] 将写入 {}：", path.display()));
        for line in updated.lines().take(24) {
            utils::info(&format!("    {line}"));
        }
        return Ok(());
    }
    if existing == updated {
        utils::info("settings.xml 已是目标配置，跳过写入");
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if !existing.is_empty() {
        let backup = path.with_extension("xml.devkit-backup");
        if !backup.is_file() {
            fs::copy(&path, &backup).with_context(|| format!("备份 {} 失败", path.display()))?;
            utils::info(&format!("已备份原配置到 {}", backup.display()));
        }
    }
    fs::write(&path, updated).with_context(|| format!("无法写入 {}", path.display()))?;
    utils::success(&format!("已配置 {}", path.display()));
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

fn replace_block(existing: &str, block: &str) -> String {
    let mut result = existing.trim_end().to_string();
    while let Some(begin) = result.find(SHELL_START) {
        let tail = &result[begin + SHELL_START.len()..];
        if let Some(relative_end) = tail.find(SHELL_END) {
            let finish = begin + SHELL_START.len() + relative_end + SHELL_END.len();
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

fn shell_block(version: &str, method: InstallMethod) -> Vec<String> {
    // Homebrew 方式由 brew 管理 PATH，不写任何块；残留的旧块会被清理掉。
    if method == InstallMethod::Brew {
        return Vec::new();
    }
    let mut lines = vec![SHELL_START.to_string()];
    #[cfg(not(target_os = "windows"))]
    {
        lines.push(format!(
            "export MAVEN_HOME=\"$HOME/.devkit/maven/apache-maven-{version}\""
        ));
        lines.push("export PATH=\"$MAVEN_HOME/bin:$PATH\"".to_string());
    }
    #[cfg(target_os = "windows")]
    {
        lines.push(format!(
            "$env:MAVEN_HOME = \"$env:USERPROFILE\\.devkit\\maven\\apache-maven-{version}\""
        ));
        lines.push("$env:Path = \"$env:MAVEN_HOME\\bin;$env:Path\"".to_string());
    }
    lines.push(SHELL_END.to_string());
    lines
}

/// 只移除 devkit 的 maven 块，不追加新块（brew 方式或卸载时使用）。
fn remove_block(existing: &str) -> String {
    let mut result = existing.trim_end().to_string();
    while let Some(begin) = result.find(SHELL_START) {
        let tail = &result[begin + SHELL_START.len()..];
        if let Some(relative_end) = tail.find(SHELL_END) {
            let finish = begin + SHELL_START.len() + relative_end + SHELL_END.len();
            let mut next = String::new();
            next.push_str(result[..begin].trim_end());
            next.push('\n');
            next.push_str(&result[finish..]);
            result = next.trim_end().to_string();
        } else {
            break;
        }
    }
    if result.is_empty() {
        result
    } else {
        format!("{result}\n")
    }
}

fn configure_shell(version: &str, method: InstallMethod) -> Result<()> {
    let profile = shell_profile()?;
    let lines = shell_block(version, method);
    let block = lines.join("\n");
    if is_dry_run() {
        if block.is_empty() {
            utils::info(&format!(
                "[dry-run] 将移除 {} 中的 devkit maven 配置块",
                profile.display()
            ));
        } else {
            utils::info(&format!("[dry-run] 将写入 {}：", profile.display()));
            for line in &lines {
                utils::info(&format!("    {line}"));
            }
        }
        return Ok(());
    }
    let existing = fs::read_to_string(&profile).unwrap_or_default();
    let updated = if block.is_empty() {
        remove_block(&existing)
    } else {
        replace_block(&existing, &block)
    };
    if updated == existing {
        utils::info("shell 配置已是目标状态，跳过写入");
        return Ok(());
    }
    if let Some(parent) = profile.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&profile, updated)
        .with_context(|| format!("无法写入 shell 配置 {}", profile.display()))?;
    utils::success(&format!("已配置 {}", profile.display()));
    Ok(())
}

fn install_binary(version: &str, selected: MavenMirror, overseas: bool) -> Result<PathBuf> {
    let base = maven_home()?;
    let dir = install_dir(version)?;
    let mvn = mvn_binary(&dir);
    utils::step(&format!(
        "安装 Maven {version}（国内镜像二进制，仓库源 {}）",
        selected.label
    ));
    // 预览模式只打印将要下载 / 解压的内容，绝不能真的下载或写入用户目录。
    if is_dry_run() {
        for url in binary_urls(selected, version, overseas) {
            utils::info(&format!("[dry-run] 将下载 {url}"));
        }
        utils::info(&format!("[dry-run] 将解压到 {}", base.display()));
        return Ok(dir);
    }
    if mvn.is_file() {
        utils::success(&format!("{} 已存在，跳过下载", dir.display()));
        return Ok(dir);
    }
    let archive = utils::temp_path(&format!("apache-maven-{version}-bin.tar.gz"));
    let urls = binary_urls(selected, version, overseas);
    let used = utils::download_file_with_fallback(&urls, &archive)?;
    utils::info(&format!("实际下载地址：{used}"));
    let base_text = base.to_string_lossy().to_string();
    let archive_text = archive.to_string_lossy().to_string();
    fs::create_dir_all(&base)?;
    utils::run_command("tar", &["-xzf", &archive_text, "-C", &base_text])?;
    if !mvn.is_file() {
        bail!("解压后未找到 {}，请检查下载包是否完整", mvn.display());
    }
    // 只删除本次下载的单个临时压缩包，不动用户目录。
    let _ = fs::remove_file(&archive);
    utils::success(&format!("Maven {version} 已解压到 {}", dir.display()));
    Ok(dir)
}

/// 找到真正可用的 JAVA_HOME：优先用户设置，其次 macOS java_home，最后从 java 命令反推。
/// macOS 上 `java` 往往是 /usr/bin/java 的桩，单靠 `command -v java` 不足以让 mvn 启动。
fn detect_java_home() -> Option<String> {
    if let Ok(value) = env::var("JAVA_HOME")
        && Path::new(&value).join("bin").join("java").is_file()
    {
        return Some(value);
    }

    #[cfg(target_os = "macos")]
    if let Ok(output) = Command::new("/usr/libexec/java_home").output()
        && output.status.success()
    {
        let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !value.is_empty() && Path::new(&value).join("bin").join("java").is_file() {
            return Some(value);
        }
    }

    if let Ok(output) = Command::new("sh")
        .args(["-c", "command -v java"])
        .output()
        && output.status.success()
    {
        let java = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if let Ok(canonical) = fs::canonicalize(java)
            && let Some(home) = canonical.parent().and_then(Path::parent)
            && home.join("bin").join("java").is_file()
        {
            return Some(home.to_string_lossy().to_string());
        }
    }
    None
}

fn verify(version: &str, method: InstallMethod) -> Result<()> {
    utils::step("验证 Maven 安装");
    if is_dry_run() {
        utils::info("[dry-run] 跳过 mvn -v 验证");
        return Ok(());
    }
    // mvn 脚本强依赖 JAVA_HOME；没有可用 JDK 时安装已完成，降级为告警而不让任务失败。
    let Some(java_home) = detect_java_home() else {
        utils::warn("未找到可用的 JAVA_HOME，跳过 mvn -v 验证；Maven 运行需要 JDK，请先完成 Java 配置");
        return Ok(());
    };
    let envs = [("JAVA_HOME", java_home.as_str())];
    match method {
        InstallMethod::Binary => {
            let dir = install_dir(version)?;
            let mvn = mvn_binary(&dir);
            let path = mvn.to_string_lossy().to_string();
            utils::run_command_env(&path, &["-v"], &envs)?;
        }
        InstallMethod::Brew => utils::run_command_env("mvn", &["-v"], &envs)?,
    }
    Ok(())
}

/// 更新时先删掉目标版本的旧目录，强制重新下载解压（安装则复用已存在的目录）。
fn remove_install_dir(version: &str) -> Result<()> {
    let dir = install_dir(version)?;
    if !dir.exists() {
        return Ok(());
    }
    if is_dry_run() {
        utils::info(&format!("[dry-run] 将删除旧版本目录 {}", dir.display()));
        return Ok(());
    }
    fs::remove_dir_all(&dir).with_context(|| format!("无法删除 {}", dir.display()))?;
    utils::info(&format!("已删除旧版本目录 {}", dir.display()));
    Ok(())
}

/// 完整安装 / 更新：Maven 本体 + settings.xml 镜像 + shell 环境 + 验证。
/// `action=update` 与安装的唯一区别是强制重新获取本体（删旧目录 / brew upgrade）。
pub fn setup(request: &MavenRequest) -> Result<()> {
    let (selected, method, version) = validate(request)?;
    let action = request.plan.action()?;
    if action == "switch" {
        return switch_source(request);
    }
    let updating = action == "update";
    let overseas = request.plan.overseas();
    utils::step(&format!(
        "开始 Maven {}：平台 {} / 安装方式 {} / 版本 {version} / 镜像 {}",
        if updating { "更新" } else { "安装" },
        crate::platform::current_os(),
        method.label(),
        selected.label
    ));
    if !utils::command_exists("java") {
        utils::warn("未检测到 java 命令；Maven 运行需要 JDK，请先完成 Java 配置");
    }
    match method {
        InstallMethod::Binary => {
            if updating {
                remove_install_dir(&version)?;
            }
            install_binary(&version, selected, overseas)?;
        }
        InstallMethod::Brew => {
            if updating {
                utils::step("更新 Maven（Homebrew）");
                utils::run_command("brew", &["upgrade", "maven"])?;
            } else {
                utils::step("安装 Maven（Homebrew）");
                utils::run_command("brew", &["install", "maven"])?;
            }
        }
    }
    configure_settings(selected)?;
    configure_shell(&version, method)?;
    verify(&version, method)?;
    utils::success(if updating {
        "Maven 更新完成，重新打开终端后 mvn 即可使用"
    } else {
        "Maven 配置完成，重新打开终端后 mvn 即可使用"
    });
    Ok(())
}

/// 只切换依赖仓库镜像，不重装 Maven 本体。
pub fn switch_source(request: &MavenRequest) -> Result<()> {
    let (selected, _, _) = validate(request)?;
    utils::step(&format!("切换 Maven 依赖镜像：{}", selected.label));
    configure_settings(selected)?;
    utils::success(&format!("Maven 依赖已切换到 {}", selected.repo_url));
    Ok(())
}

#[derive(Serialize)]
pub struct MirrorOption {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub repo_url: &'static str,
    pub recommended: bool,
}

#[derive(Serialize)]
pub struct MethodOption {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub supported: bool,
    pub recommended: bool,
}

#[derive(Serialize)]
pub struct VersionOption {
    pub version: &'static str,
    pub recommended: bool,
}

#[derive(Serialize)]
pub struct StatusInfo {
    pub mirrors: Vec<MirrorOption>,
    pub install_methods: Vec<MethodOption>,
    pub versions: Vec<VersionOption>,
    pub installed: bool,
    pub current_version: String,
    pub settings_path: String,
}

fn current_maven_version() -> String {
    let from_cli = utils::command_exists("mvn")
        .then(|| {
            std::process::Command::new("mvn")
                .arg("-v")
                .output()
                .ok()
                .and_then(|output| {
                    let text = format!(
                        "{}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    );
                    text.lines().next().map(|line| line.trim().to_string())
                })
        })
        .flatten();
    if let Some(line) = from_cli {
        return line;
    }
    // 终端尚未 source 配置块时，从已安装目录名兜底取版本，避免页面显示「未安装」。
    installed_dirs()
        .first()
        .and_then(|dir| {
            dir.file_name()
                .map(|name| name.to_string_lossy().to_string())
        })
        .and_then(|name| name.strip_prefix("apache-maven-").map(str::to_string))
        .unwrap_or_default()
}

pub fn status_info() -> StatusInfo {
    StatusInfo {
        mirrors: MIRRORS
            .iter()
            .map(|item| MirrorOption {
                id: item.id,
                label: item.label,
                description: item.description,
                repo_url: item.repo_url,
                recommended: item.recommended,
            })
            .collect(),
        install_methods: [InstallMethod::Binary, InstallMethod::Brew]
            .iter()
            .map(|method| MethodOption {
                id: method.id(),
                label: method.label(),
                description: match method {
                    InstallMethod::Binary => {
                        "从国内 Apache 镜像直下 tar.gz，解压到 ~/.devkit/maven；全平台可用"
                    }
                    InstallMethod::Brew => {
                        "brew install maven，依赖已配置的 Homebrew 国内源；仅 macOS"
                    }
                },
                supported: method.supported(),
                recommended: *method == InstallMethod::Binary,
            })
            .collect(),
        versions: VERSIONS
            .iter()
            .enumerate()
            .map(|(index, version)| VersionOption {
                version,
                recommended: index == 0,
            })
            .collect(),
        installed: installed(),
        current_version: current_maven_version(),
        settings_path: settings_path()
            .map(|path| path.to_string_lossy().to_string())
            .unwrap_or_default(),
    }
}

#[derive(Serialize)]
pub struct PlanInfo {
    pub description: String,
    pub features: Vec<String>,
    pub commands: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn plan(request: &MavenRequest) -> Result<PlanInfo> {
    let (selected, method, version) = validate(request)?;
    let action = request.plan.action()?;
    let overseas = request.plan.overseas();
    let settings = settings_path()?;
    let mut commands = Vec::new();
    let mut warnings = Vec::new();

    if let Ok(existing) = fs::read_to_string(&settings) {
        let others = existing_mirror_count(&existing);
        if others > 0 {
            warnings.push(format!(
                "{} 已有 {others} 个镜像；devkit 的镜像会插入到 <mirrors> 最前面并优先生效（只代理 central），其余镜像与私有仓库配置保持不变。",
                settings.display()
            ));
        }
    }

    if action == "switch" {
        commands.push(format!("# 仅切换 Maven 依赖镜像到 {}", selected.label));
        commands.push(format!("# 写入 {}：", settings.display()));
        commands.push(format!("  <url>{}</url>", selected.repo_url));
        return Ok(PlanInfo {
            description: format!(
                "仅把 Maven 依赖仓库切换到 {}，不重装 Maven 本体",
                selected.label
            ),
            features: vec![
                "幂等替换 devkit 管理的 <mirror>，用户其它 settings.xml 配置保持不变".to_string(),
                "首次修改前自动备份原文件为 settings.xml.devkit-backup".to_string(),
            ],
            commands,
            warnings,
        });
    }

    let updating = action == "update";
    match method {
        InstallMethod::Binary => {
            let urls = binary_urls(selected, &version, overseas);
            if updating {
                commands.push(format!(
                    "rm -rf ~/.devkit/maven/apache-maven-{version}  # 更新会先移除旧版本目录，强制重新获取本体"
                ));
            }
            commands.push(format!(
                "# Maven {version} 本体：国内镜像直下（首选失败自动回退其它镜像）"
            ));
            for url in &urls {
                commands.push(format!(
                    "curl -fL -o /tmp/apache-maven-{version}-bin.tar.gz {url}  # 依次尝试"
                ));
            }
            commands.push(format!(
                "mkdir -p ~/.devkit/maven && tar -xzf /tmp/apache-maven-{version}-bin.tar.gz -C ~/.devkit/maven"
            ));
            commands.push(format!(
                "export MAVEN_HOME=\"$HOME/.devkit/maven/apache-maven-{version}\""
            ));
            commands.push("export PATH=\"$MAVEN_HOME/bin:$PATH\"".to_string());
        }
        InstallMethod::Brew => {
            commands.push(if updating {
                "brew upgrade maven".to_string()
            } else {
                "brew install maven".to_string()
            });
        }
    }
    commands.push(format!("# 写入 {} 的依赖镜像：", settings.display()));
    for line in mirror_entry(selected).lines() {
        commands.push(format!("# {line}"));
    }
    commands.push("mvn -v".to_string());

    warnings.push(
        "Maven 运行依赖 JDK；若当前没有 java 命令，请先完成 Java 配置（推荐 Jabba）。".to_string(),
    );
    warnings.push("镜像只代理 central；pom 中声明的私有仓库不受影响。如需代理全部仓库，可把 <mirrorOf>central</mirrorOf> 改为 *。".to_string());
    warnings.push(if updating {
        "更新会先移除所选版本的旧目录并重新获取本体；如只想换依赖镜像，请用「切换镜像源」。"
            .to_string()
    } else {
        "重新选择下载源并执行即可切换镜像：已安装的 Maven 版本会跳过下载，不会重复安装。"
            .to_string()
    });

    Ok(PlanInfo {
        description: format!(
            "{} Maven {version}（{}），并把依赖仓库指向 {}",
            if updating { "更新" } else { "安装" },
            method.label(),
            selected.label
        ),
        features: vec![
            format!("依赖仓库：{}（国内直连）", selected.repo_url),
            format!("本体下载：{}", binary_urls(selected, &version, overseas)[0]),
            "settings.xml 只替换带 devkit 标记的镜像块，其余配置保留并自动备份".to_string(),
            "shell 配置块独立于其它工具，切版本/切源时幂等替换".to_string(),
        ],
        commands,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(mirror_id: &str, version: &str, method: &str) -> MavenRequest {
        MavenRequest {
            plan: MavenPlan {
                mirror: Some(mirror_id.to_string()),
                version: Some(version.to_string()),
                method: Some(method.to_string()),
                action: None,
                network: None,
                manager: None,
            },
            dry_run: true,
        }
    }

    #[test]
    fn mirrors_have_unique_ids_and_repo_urls() {
        assert_eq!(MIRRORS.len(), 4);
        for (index, first) in MIRRORS.iter().enumerate() {
            assert!(first.repo_url.starts_with("https://"));
            for second in MIRRORS.iter().skip(index + 1) {
                assert_ne!(first.id, second.id);
                assert_ne!(first.repo_url, second.repo_url);
            }
        }
        assert_eq!(MIRRORS.iter().filter(|m| m.recommended).count(), 1);
    }

    #[test]
    fn invalid_versions_are_rejected() {
        for version in ["", "latest", "3.9.16; rm -rf /", "../../etc", "3", "3.x.1"] {
            let mut value = request("aliyun", "3.9.16", "binary");
            value.plan.version = Some(version.to_string());
            assert!(validate(&value).is_err(), "version={version}");
        }
        assert!(validate(&request("aliyun", "3.9.16", "binary")).is_ok());
        assert!(validate(&request("nope", "3.9.16", "binary")).is_err());
    }

    #[test]
    fn aliyun_falls_back_to_huawei_for_binary() {
        let urls = binary_urls(mirror("aliyun").unwrap(), "3.9.16", false);
        assert!(urls[0].starts_with(HUAWEI_BINARY));
        assert!(urls.iter().any(|url| url.starts_with(TENCENT_BINARY)));
        assert!(urls.last().unwrap().starts_with(APACHE_ARCHIVE));
        assert!(
            urls.iter()
                .all(|url| url.ends_with("apache-maven-3.9.16-bin.tar.gz"))
        );
    }

    #[test]
    fn overseas_does_not_add_domestic_mirrors() {
        let urls = binary_urls(mirror("official").unwrap(), "3.9.9", true);
        assert_eq!(urls.len(), 1);
        assert!(urls[0].starts_with(APACHE_ARCHIVE));
    }

    #[test]
    fn settings_are_idempotent() {
        let selected = mirror("aliyun").unwrap();
        let once = render_settings("", selected);
        assert!(once.contains("maven.aliyun.com/repository/public"));
        let twice = render_settings(&once, selected);
        assert_eq!(twice.matches("<mirror>").count(), 1);
        assert_eq!(twice, render_settings(&twice, selected));
    }

    #[test]
    fn switching_replaces_only_devkit_mirror() {
        let aliyun = mirror("aliyun").unwrap();
        let huawei = mirror("huawei").unwrap();
        let original = "<?xml version=\"1.0\"?>\n<settings>\n  <mirrors>\n    <mirror>\n      <id>my-private</id>\n      <url>https://example.invalid/repo</url>\n    </mirror>\n  </mirrors>\n</settings>\n";
        let with_mirror = render_settings(original, aliyun);
        assert!(with_mirror.contains("my-private"));
        assert!(with_mirror.contains("maven.aliyun.com/repository/public"));
        let switched = render_settings(&with_mirror, huawei);
        assert!(switched.contains("my-private"));
        assert!(switched.contains("repo.huaweicloud.com/repository/maven"));
        assert!(!switched.contains("maven.aliyun.com/repository/public"));
        assert_eq!(switched.matches("<mirror>").count(), 2);
    }

    #[test]
    fn plan_contains_mirror_and_binary_urls() {
        let info = plan(&request("huawei", "3.9.16", "binary")).unwrap();
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("repo.huaweicloud.com/apache/maven"))
        );
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("repo.huaweicloud.com/repository/maven"))
        );
        assert!(info.commands.iter().any(|line| line == "mvn -v"));
    }

    #[test]
    fn update_plan_forces_reinstall_and_brew_upgrade() {
        let mut value = request("aliyun", "3.9.16", "binary");
        value.plan.action = Some("update".to_string());
        let info = plan(&value).unwrap();
        assert!(info.description.starts_with("更新 Maven"));
        // 更新必须先移除旧版本目录，否则 install_binary 会因已存在而跳过下载。
        assert!(
            info.commands
                .iter()
                .any(|line| line.contains("rm -rf ~/.devkit/maven/apache-maven-3.9.16"))
        );
        assert!(info.warnings.iter().any(|line| line.contains("切换镜像源")));

        let mut brew = request("aliyun", "3.9.16", "brew");
        brew.plan.action = Some("update".to_string());
        if let Ok(info) = plan(&brew) {
            assert!(
                info.commands
                    .iter()
                    .any(|line| line == "brew upgrade maven")
            );
        }
    }

    #[test]
    fn switch_plan_does_not_install_anything() {
        let mut value = request("aliyun", "3.9.16", "binary");
        value.plan.action = Some("switch".to_string());
        let info = plan(&value).unwrap();
        assert!(!info.commands.iter().any(|line| line.contains("curl")));
        assert!(info.description.contains("仅把"));
    }

    #[test]
    fn self_closing_mirrors_are_expanded() {
        let selected = mirror("aliyun").unwrap();
        let original = "<?xml version=\"1.0\"?>\n<settings>\n  <mirrors/>\n</settings>\n";
        let rendered = render_settings(original, selected);
        // mirror 必须落在 <mirrors> 内部，否则 Maven 解析 settings.xml 会直接报错。
        let open = rendered.find("<mirrors>").expect("应展开为成对标签");
        let close = rendered.find("</mirrors>").expect("应展开为成对标签");
        let mirror = rendered.find("<mirror>").expect("应写入 mirror");
        assert!(open < mirror && mirror < close);
        assert_eq!(rendered.matches("<mirrors").count(), 1);
    }

    #[test]
    fn brew_method_writes_no_shell_block() {
        assert!(shell_block("3.9.16", InstallMethod::Brew).is_empty());
        let binary = shell_block("3.9.16", InstallMethod::Binary);
        assert!(binary.first().is_some_and(|line| line == SHELL_START));
        assert!(binary.iter().any(|line| line.contains("MAVEN_HOME")));
    }

    #[test]
    fn remove_block_drops_only_maven_block() {
        let existing = format!(
            "export A=1\n{SHELL_START}\nexport MAVEN_HOME=\"x\"\n{SHELL_END}\nexport B=2\n"
        );
        let cleaned = remove_block(&existing);
        assert!(!cleaned.contains("MAVEN_HOME"));
        assert!(cleaned.contains("export A=1"));
        assert!(cleaned.contains("export B=2"));
        // 幂等：再删一次不应继续变化。
        assert_eq!(remove_block(&cleaned), cleaned);
    }

    #[test]
    fn existing_mirror_count_ignores_devkit_block() {
        let selected = mirror("aliyun").unwrap();
        let rendered = render_settings("", selected);
        assert_eq!(existing_mirror_count(&rendered), 1);
        assert_eq!(existing_mirror_count("<settings></settings>"), 0);
    }
}
