#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

use crate::manager::PackageManager;
use crate::tools::Tool;
use anyhow::Result;
#[cfg(not(target_os = "macos"))]
use anyhow::bail;
use serde::Serialize;

/// macOS 架构与前置依赖检查结果；非 macOS 时为 None。
#[derive(Serialize)]
pub struct MacInfo {
    pub arch: &'static str,
    pub arch_label: &'static str,
    pub brew_prefix: &'static str,
    pub brew_installed: bool,
    pub brew_on_path: bool,
    pub brew_other_arch: bool,
    pub clt_installed: bool,
    pub xcode_installed: bool,
    pub rosetta: bool,
}

pub fn mac_info() -> Option<MacInfo> {
    #[cfg(target_os = "macos")]
    {
        Some(macos::mac_info())
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// macOS 主版本号（13.7.8 -> 13）；非 macOS 或读取失败返回 None。
pub fn macos_major_version() -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        macos::macos_major_version()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Homebrew 是否为当前 macOS 提供预编译 bottle。
///
/// Homebrew 对 macOS 13（Ventura）及更早版本已停止构建 bottle（Tier 3），
/// 安装任何 formula 都会回退到源码编译，并从 raw.githubusercontent.com 拉取
/// formula 定义与上游源码。这一步不走 HOMEBREW_API_DOMAIN / HOMEBREW_BOTTLE_DOMAIN，
/// 任何国内镜像都无法加速，只能靠代理或升级系统。
pub fn brew_lacks_bottle() -> bool {
    macos_major_version().is_some_and(|major| major <= 13)
}

pub fn current_os() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "macOS"
    }
    #[cfg(target_os = "windows")]
    {
        "Windows"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "未支持的操作系统"
    }
}

pub fn is_supported() -> bool {
    cfg!(any(target_os = "macos", target_os = "windows"))
}

/// 安装 Xcode Command Line Tools（新电脑必须先于 Homebrew）。
pub fn install_command_line_tools() -> Result<()> {
    #[cfg(target_os = "macos")]
    return macos::ensure_command_line_tools();

    #[cfg(not(target_os = "macos"))]
    bail!("Command Line Tools 仅可在 macOS 上安装");
}

/// 安装所选包管理器及其系统前置依赖。
pub fn install_prerequisites(manager: PackageManager) -> Result<()> {
    #[cfg(target_os = "macos")]
    return macos::install_prerequisites(manager);

    #[cfg(target_os = "windows")]
    return windows::install_prerequisites(manager);

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = manager;
        bail!("当前平台不受支持，本工具仅适用于 macOS 与 Windows");
    }
}

pub fn install_tool(manager: PackageManager, tool: Tool) -> Result<()> {
    #[cfg(target_os = "macos")]
    return macos::install_tool(manager, tool);

    #[cfg(target_os = "windows")]
    return windows::install_tool(manager, tool);

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (manager, tool);
        bail!("当前平台不受支持，本工具仅适用于 macOS 与 Windows");
    }
}
