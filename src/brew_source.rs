//! Homebrew 镜像源管理：把 brew/core/cask 的 git remote 与 API / bottle 域名统一切换。
//! Homebrew 4.x 起元数据走 JSON API（HOMEBREW_API_DOMAIN），二进制包走 HOMEBREW_BOTTLE_DOMAIN，
//! 两者必须一起设置；shell 配置块幂等写入，可反复执行。

// 模块整体只在 macOS 的 Web 页面中使用，Windows 构建下抑制未使用告警。
#![allow(dead_code)]

use crate::utils::{self, is_dry_run};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// 内置镜像源。official 使用 Homebrew 默认地址（不写镜像环境变量）。
pub const SOURCES: [BrewSource; 5] = [
    BrewSource {
        id: "official",
        label: "官方源",
        description: "Homebrew 官方仓库与 ghcr.io 二进制包，国外网络直连最快",
        recommended: false,
        brew_remote: "https://github.com/Homebrew/brew.git",
        core_remote: "https://github.com/Homebrew/homebrew-core.git",
        cask_remote: "https://github.com/Homebrew/homebrew-cask.git",
        api_domain: "https://formulae.brew.sh/api",
        bottle_domain: "https://ghcr.io",
    },
    BrewSource {
        id: "tuna",
        label: "清华大学",
        description: "清华 TUNA 镜像，更新频率高；部分网络出口可能无法访问，可点「检测源」确认",
        recommended: false,
        brew_remote: "https://mirrors.tuna.tsinghua.edu.cn/git/homebrew/brew.git",
        core_remote: "https://mirrors.tuna.tsinghua.edu.cn/git/homebrew/homebrew-core.git",
        cask_remote: "https://mirrors.tuna.tsinghua.edu.cn/git/homebrew/homebrew-cask.git",
        api_domain: "https://mirrors.tuna.tsinghua.edu.cn/homebrew-bottles/api",
        bottle_domain: "https://mirrors.tuna.tsinghua.edu.cn/homebrew-bottles",
    },
    BrewSource {
        id: "ustc",
        label: "中科大",
        description: "中国科学技术大学镜像，稳定性好，API 路径支持及时",
        recommended: false,
        brew_remote: "https://mirrors.ustc.edu.cn/brew.git",
        core_remote: "https://mirrors.ustc.edu.cn/homebrew-core.git",
        cask_remote: "https://mirrors.ustc.edu.cn/homebrew-cask.git",
        api_domain: "https://mirrors.ustc.edu.cn/homebrew-bottles/api",
        bottle_domain: "https://mirrors.ustc.edu.cn/homebrew-bottles",
    },
    BrewSource {
        id: "aliyun",
        label: "阿里云",
        description: "阿里云镜像站，国内带宽充足",
        recommended: false,
        brew_remote: "https://mirrors.aliyun.com/homebrew/brew.git",
        core_remote: "https://mirrors.aliyun.com/homebrew/homebrew-core.git",
        cask_remote: "https://mirrors.aliyun.com/homebrew/homebrew-cask.git",
        api_domain: "https://mirrors.aliyun.com/homebrew/homebrew-bottles/api",
        bottle_domain: "https://mirrors.aliyun.com/homebrew/homebrew-bottles",
    },
    BrewSource {
        id: "huawei",
        label: "华为云",
        description: "华为云镜像站，国内访问稳定，bottle 与 API 齐全（推荐）",
        recommended: true,
        brew_remote: "https://repo.huaweicloud.com/homebrew/brew.git",
        core_remote: "https://repo.huaweicloud.com/homebrew/homebrew-core.git",
        cask_remote: "https://repo.huaweicloud.com/homebrew/homebrew-cask.git",
        api_domain: "https://repo.huaweicloud.com/homebrew/homebrew-bottles/api",
        bottle_domain: "https://repo.huaweicloud.com/homebrew/homebrew-bottles",
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrewSource {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub recommended: bool,
    pub brew_remote: &'static str,
    pub core_remote: &'static str,
    pub cask_remote: &'static str,
    pub api_domain: &'static str,
    pub bottle_domain: &'static str,
}

impl BrewSource {
    pub fn parse(value: &str) -> Option<Self> {
        SOURCES
            .iter()
            .find(|source| source.id == value.trim().to_ascii_lowercase())
            .copied()
    }

    /// 该源是否已经体现在当前 shell 配置里（official 以无镜像块为准）。
    pub fn is_configured(self) -> bool {
        let (_, configured_id) = configured_block();
        configured_id.as_deref() == Some(self.id)
    }
}

#[derive(Serialize)]
pub struct SourceOption {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub recommended: bool,
    pub api_domain: &'static str,
    pub bottle_domain: &'static str,
}

#[derive(Serialize)]
pub struct StatusInfo {
    pub sources: Vec<SourceOption>,
    pub current: Option<String>,
    pub brew_installed: bool,
    pub profile: String,
}

pub fn status_info() -> StatusInfo {
    let sources = SOURCES
        .iter()
        .map(|source| SourceOption {
            id: source.id,
            label: source.label,
            description: source.description,
            recommended: source.recommended,
            api_domain: source.api_domain,
            bottle_domain: source.bottle_domain,
        })
        .collect();

    // 当前源只返回用户曾经主动保存过的选择；未选择时返回 null，绝不推断默认值。
    let (profile, current) = configured_block();

    StatusInfo {
        sources,
        current,
        brew_installed: utils::command_exists("brew"),
        profile: profile
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("shell 配置")
            .to_string(),
    }
}

/// 读取 shell 配置里的 devkit brew 块，返回 (配置文件, 块中记录的源 id)。
fn configured_block() -> (PathBuf, Option<String>) {
    let profile = shell_profile_path();
    let content = fs::read_to_string(&profile).unwrap_or_default();
    let mut id = None;
    for line in content.lines() {
        if let Some(value) = line.strip_prefix("# devkit brew source: ") {
            id = Some(value.trim().to_string());
        }
    }
    (profile, id)
}

fn shell_profile_path() -> PathBuf {
    let home = utils::home_dir().unwrap_or_else(|_| PathBuf::from("."));
    #[cfg(windows)]
    {
        home.join("Documents")
            .join("PowerShell")
            .join("Microsoft.PowerShell_profile.ps1")
    }
    #[cfg(not(windows))]
    {
        let shell = std::env::var("SHELL").unwrap_or_default();
        if shell.ends_with("zsh") {
            home.join(".zshrc")
        } else {
            home.join(".bashrc")
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct BrewSourceRequest {
    pub source: String,
    #[serde(default)]
    pub skip_remote: bool,
    #[serde(default)]
    pub dry_run: bool,
}

#[allow(unused_variables)]
pub fn validate(request: &BrewSourceRequest) -> Result<BrewSource> {
    #[cfg(target_os = "windows")]
    {
        Err(anyhow::anyhow!(
            "Homebrew 仅适用于 macOS，Windows 请选择 winget / Scoop / Chocolatey"
        ))
    }
    #[cfg(not(target_os = "windows"))]
    {
        BrewSource::parse(&request.source)
            .with_context(|| format!("未知的 Homebrew 源：{}", request.source))
    }
}

/// 切换源：更新 git remote（可选）+ 幂等写入 shell 环境变量块。
pub fn apply(request: &BrewSourceRequest) -> Result<()> {
    let source = validate(request)?;
    utils::step(&format!("切换 Homebrew 源：{}", source.label));

    if !request.skip_remote && utils::command_exists("brew") {
        set_remotes(source)?;
    } else if utils::command_exists("brew") || !is_dry_run() {
        utils::info("跳过更新 git remote（brew 未安装或用户指定跳过）");
    }

    configure_shell(source)?;
    utils::success(&format!(
        "已切换到 {}：重开终端后生效；本任务后续 brew 命令会直接使用新源",
        source.label
    ));
    Ok(())
}

fn set_remotes(source: BrewSource) -> Result<()> {
    if is_dry_run() {
        utils::info(&format!(
            "[dry-run] 将 brew/core/cask 的 git remote 指向 {}",
            source.label
        ));
        return Ok(());
    }

    let repos = [
        ("brew", "$(brew --repo)", source.brew_remote),
        ("core", "$(brew --repo homebrew/core)", source.core_remote),
        ("cask", "$(brew --repo homebrew/cask)", source.cask_remote),
    ];
    for (name, repo, remote) in repos {
        let script = format!("git -C {repo} remote set-url origin {remote} 2>/dev/null || true");
        let result = Command::new("/bin/bash").args(["-c", &script]).output();
        match result {
            Ok(output) if output.status.success() => {
                utils::info(&format!("{name} remote → {remote}"));
            }
            _ => utils::info(&format!(
                "{name} tap 不存在或无变更，跳过（不影响 bottle/API 源）"
            )),
        }
    }
    Ok(())
}

fn shell_block(source: BrewSource) -> String {
    let mut lines = vec![
        "# >>> devkit brew >>>".to_string(),
        format!("# devkit brew source: {}", source.id),
    ];
    if source.id == "official" {
        lines.push("unset HOMEBREW_API_DOMAIN".to_string());
        lines.push("unset HOMEBREW_BOTTLE_DOMAIN".to_string());
    } else {
        lines.push(format!(
            "export HOMEBREW_API_DOMAIN=\"{}\"",
            source.api_domain
        ));
        lines.push(format!(
            "export HOMEBREW_BOTTLE_DOMAIN=\"{}\"",
            source.bottle_domain
        ));
    }
    lines.push("# <<< devkit brew <<<".to_string());
    lines.join("\n")
}

/// 把用户本次显式选择的源应用到当前进程环境，供随后同一任务内的 brew 命令使用。
/// 只接受调用方传入的源 id，绝不读取 shell 配置或环境变量做默认推断。
pub fn use_selected(source_id: &str) -> Result<BrewSource> {
    let source =
        BrewSource::parse(source_id).with_context(|| format!("未知的 Homebrew 源：{source_id}"))?;
    set_process_env(source);
    utils::info(&format!("按你的选择使用 Homebrew 源：{}", source.label));
    Ok(source)
}

fn set_process_env(source: BrewSource) {
    // 新电脑首次安装 brew 时也要走用户所选源，而不只是设置 API / bottle 域名。
    unsafe {
        std::env::set_var("HOMEBREW_BREW_GIT_REMOTE", source.brew_remote);
        std::env::set_var("HOMEBREW_CORE_GIT_REMOTE", source.core_remote);
    }
    if source.id == "official" {
        unsafe { std::env::remove_var("HOMEBREW_API_DOMAIN") };
        unsafe { std::env::remove_var("HOMEBREW_BOTTLE_DOMAIN") };
    } else {
        unsafe { std::env::set_var("HOMEBREW_API_DOMAIN", source.api_domain) };
        unsafe { std::env::set_var("HOMEBREW_BOTTLE_DOMAIN", source.bottle_domain) };
    }
}

fn configure_shell(source: BrewSource) -> Result<()> {
    let profile = shell_profile_path();
    let block = shell_block(source);

    if is_dry_run() {
        utils::info(&format!("[dry-run] 将写入 {}：", profile.display()));
        for line in block.lines() {
            utils::info(&format!("    {line}"));
        }
        return Ok(());
    }

    let existing = fs::read_to_string(&profile).unwrap_or_default();
    let updated = replace_block(
        &existing,
        "# >>> devkit brew >>>",
        "# <<< devkit brew <<<",
        &block,
    );
    if let Some(parent) = profile.parent() {
        fs::create_dir_all(parent).with_context(|| format!("无法创建目录 {}", parent.display()))?;
    }
    fs::write(&profile, updated)
        .with_context(|| format!("无法写入 shell 配置 {}", profile.display()))?;

    // 令当前进程后续 brew 命令立即走新源。
    set_process_env(source);

    utils::success(&format!("已写入 {}（幂等块）", profile.display()));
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

#[derive(Serialize)]
pub struct PlanInfo {
    pub description: String,
    pub features: Vec<String>,
    pub commands: Vec<String>,
}

/// 供页面展示的源切换说明与命令预览。
pub fn plan(source: BrewSource) -> PlanInfo {
    PlanInfo {
        description: format!(
            "将 Homebrew 的仓库、元数据 API 与二进制包统一切换到{}。写入 shell 配置幂等，可随时换回或切换其他源。",
            source.label
        ),
        features: vec![
            format!("brew/core/cask 的 git remote → {}", source.bottle_domain),
            format!("HOMEBREW_API_DOMAIN → {}", source.api_domain),
            format!("HOMEBREW_BOTTLE_DOMAIN → {}", source.bottle_domain),
            "幂等写入 shell 配置，重开终端后持续生效".to_string(),
        ],
        commands: preview_commands(source),
    }
}

pub fn preview_commands(source: BrewSource) -> Vec<String> {
    let mut commands = vec![format!("# 切换到 {}", source.label)];
    commands.push(format!(
        "git -C \"$(brew --repo)\" remote set-url origin {}",
        source.brew_remote
    ));
    commands.push(format!(
        "git -C \"$(brew --repo homebrew/core)\" remote set-url origin {}",
        source.core_remote
    ));
    commands.push(format!(
        "git -C \"$(brew --repo homebrew/cask)\" remote set-url origin {}",
        source.cask_remote
    ));
    if source.id == "official" {
        commands.push("unset HOMEBREW_API_DOMAIN".to_string());
        commands.push("unset HOMEBREW_BOTTLE_DOMAIN".to_string());
    } else {
        commands.push(format!(
            "export HOMEBREW_API_DOMAIN=\"{}\"",
            source.api_domain
        ));
        commands.push(format!(
            "export HOMEBREW_BOTTLE_DOMAIN=\"{}\"",
            source.bottle_domain
        ));
    }
    commands.push("# 写入 shell 配置（幂等块）".to_string());
    commands.push("brew update".to_string());
    commands
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_ids_are_unique() {
        let mut ids: Vec<&str> = SOURCES.iter().map(|source| source.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), SOURCES.len());
    }

    #[test]
    fn replace_block_is_idempotent() {
        let first = BrewSource::parse("tuna").unwrap();
        let block = shell_block(first);
        let once = replace_block(
            "# existing\n",
            "# >>> devkit brew >>>",
            "# <<< devkit brew <<<",
            &block,
        );
        let twice = replace_block(
            &once,
            "# >>> devkit brew >>>",
            "# <<< devkit brew <<<",
            &block,
        );
        assert_eq!(twice.matches("# >>> devkit brew >>>").count(), 1);
        assert!(twice.contains("# existing"));
    }
}
