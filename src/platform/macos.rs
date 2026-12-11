use crate::manager::PackageManager;
use crate::tools::{self, Tool};
use crate::utils::{self, is_dry_run};
use anyhow::{Result, bail};
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

const BREW_INSTALL_URL: &str = "https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh";
const CLT_WAIT_SECONDS: u64 = 15 * 60;

/// Mac 芯片架构。用 sysctl 而非编译目标判断，避免 Rosetta 下把 Apple Silicon 识别成 Intel。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacArch {
    Arm64,
    X86_64,
}

impl MacArch {
    pub fn detect() -> Self {
        if sysctl_value("hw.optional.arm64").as_deref() == Some("1") {
            MacArch::Arm64
        } else {
            MacArch::X86_64
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            MacArch::Arm64 => "arm64",
            MacArch::X86_64 => "x86_64",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MacArch::Arm64 => "Apple Silicon (arm64)",
            MacArch::X86_64 => "Intel (x86_64)",
        }
    }

    pub fn brew_prefix(self) -> &'static str {
        match self {
            MacArch::Arm64 => "/opt/homebrew",
            MacArch::X86_64 => "/usr/local",
        }
    }

    fn other_brew_prefix(self) -> &'static str {
        match self {
            MacArch::Arm64 => "/usr/local",
            MacArch::X86_64 => "/opt/homebrew",
        }
    }
}

fn sysctl_value(key: &str) -> Option<String> {
    Command::new("sysctl")
        .arg("-n")
        .arg(key)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// sw_vers -productVersion 的主版本号，例如 13.7.8 -> 13。
pub fn macos_major_version() -> Option<u32> {
    let output = Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let version = String::from_utf8_lossy(&output.stdout);
    version.trim().split('.').next()?.parse::<u32>().ok()
}

fn brew_at(prefix: &str) -> bool {
    Path::new(prefix).join("bin/brew").is_file()
}

/// 完整 Xcode 与仅 Command Line Tools 分开报告。
fn xcode_installed() -> bool {
    if Path::new("/Applications/Xcode.app").is_dir() {
        return true;
    }

    Command::new("xcode-select")
        .arg("-p")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .is_some_and(|output| {
            String::from_utf8_lossy(&output.stdout).contains("Xcode.app/Contents/Developer")
        })
}

pub fn mac_info() -> crate::platform::MacInfo {
    let arch = MacArch::detect();
    crate::platform::MacInfo {
        arch: arch.id(),
        arch_label: arch.label(),
        brew_prefix: arch.brew_prefix(),
        brew_installed: brew_at(arch.brew_prefix()),
        brew_on_path: utils::command_exists("brew"),
        brew_other_arch: brew_at(arch.other_brew_prefix()),
        clt_installed: clt_ready(),
        xcode_installed: xcode_installed(),
        rosetta: sysctl_value("sysctl.proc_translated").as_deref() == Some("1"),
    }
}

pub fn install_prerequisites(manager: PackageManager) -> Result<()> {
    match manager {
        PackageManager::Brew => {
            if is_dry_run() {
                let info = mac_info();
                let yes_no = |value: bool| if value { "已安装" } else { "未安装" };
                utils::step(&format!("检查系统前置依赖（dry-run，{}）", info.arch_label));
                utils::info(&format!(
                    "Xcode Command Line Tools：{} / 完整 Xcode：{}",
                    yes_no(info.clt_installed),
                    yes_no(info.xcode_installed)
                ));
                utils::info(&format!(
                    "Homebrew（{}）：{}",
                    info.brew_prefix,
                    yes_no(info.brew_installed)
                ));
                if info.rosetta {
                    utils::warn("当前终端运行在 Rosetta 下，建议使用原生 arm64 终端安装 Homebrew");
                }
                return Ok(());
            }
            ensure_command_line_tools()?;
            ensure_homebrew()?;
        }
        PackageManager::Port => ensure_macports()?,
        _ => bail!("包管理器 {} 不支持 macOS", manager.label()),
    }
    Ok(())
}

/// 判断 Xcode Command Line Tools（或完整 Xcode）是否已提供编译工具链。
fn clt_ready() -> bool {
    if utils::run_command_checked(
        "pkgutil",
        &["--pkg-info", "com.apple.pkg.CLTools_Executables"],
    ) {
        return true;
    }

    if Path::new("/Library/Developer/CommandLineTools/usr/bin/clang").exists() {
        return true;
    }

    if utils::command_exists("xcode-select")
        && let Ok(output) = Command::new("xcode-select").arg("-p").output()
        && output.status.success()
        && String::from_utf8_lossy(&output.stdout).contains("Xcode.app/Contents/Developer")
    {
        return true;
    }

    false
}

pub fn ensure_command_line_tools() -> Result<()> {
    if clt_ready() {
        utils::info("Xcode Command Line Tools 已就绪，跳过");
        return Ok(());
    }

    utils::step("安装 Xcode Command Line Tools（与当前 macOS 匹配的版本）");
    utils::info("系统会弹出安装窗口，请按提示完成；安装完成后脚本会自动继续（最多等待 15 分钟）。");
    utils::run_command("xcode-select", &["--install"])?;

    let started = Instant::now();
    let mut last_report = 0;

    while started.elapsed() < Duration::from_secs(CLT_WAIT_SECONDS) {
        if clt_ready() {
            utils::success("Xcode Command Line Tools 安装完成");
            return Ok(());
        }

        let elapsed = started.elapsed().as_secs();
        if elapsed / 30 > last_report {
            last_report = elapsed / 30;
            utils::info(&format!(
                "仍在等待 Command Line Tools 安装…（已等待 {elapsed} 秒）"
            ));
        }
        thread::sleep(Duration::from_secs(5));
    }

    bail!("等待 Xcode Command Line Tools 超时，请手动完成系统安装后重新运行")
}

fn ensure_homebrew() -> Result<()> {
    let arch = MacArch::detect();
    let prefix = arch.brew_prefix();

    if brew_at(prefix) {
        utils::info(&format!(
            "Homebrew 已安装在 {prefix}（{}），跳过",
            arch.label()
        ));
        utils::prepend_path(Path::new(&format!("{prefix}/bin")));
        return Ok(());
    }

    if utils::command_exists("brew") {
        utils::warn(&format!(
            "PATH 中已有 brew，但不在当前架构前缀 {prefix} 下；继续使用已安装版本"
        ));
        return Ok(());
    }

    let other = arch.other_brew_prefix();
    if brew_at(other) {
        utils::warn(&format!(
            "检测到另一架构前缀 {other} 下安装了 brew，当前架构为 {}；建议另装 {prefix} 下的版本",
            arch.label()
        ));
    }

    utils::step(&format!("安装 Homebrew（{}，前缀 {prefix}）", arch.label()));

    let script = utils::temp_path("homebrew-install.sh");
    utils::download_file(BREW_INSTALL_URL, &script)?;

    let script_path = script.to_string_lossy();
    utils::run_command_env(
        "/bin/bash",
        &[script_path.as_ref()],
        &[("NONINTERACTIVE", "1")],
    )?;

    // 安装脚本只写入 shell 配置，当前进程需要手动补充 PATH；优先当前架构路径。
    for directory in [format!("{prefix}/bin"), format!("{other}/bin")] {
        if Path::new(&directory).is_dir() {
            utils::prepend_path(Path::new(&directory));
        }
    }

    if !brew_at(prefix) && !is_dry_run() {
        bail!("Homebrew 安装结束，但在 {prefix} 下找不到 brew；请确认终端架构与芯片一致后重试");
    }

    utils::success(&format!("Homebrew 安装完成（{prefix}）"));
    Ok(())
}

fn ensure_macports() -> Result<()> {
    if utils::command_exists("port") {
        utils::info("MacPorts 已安装，跳过");
        return Ok(());
    }

    if is_dry_run() {
        utils::info("[dry-run] MacPorts 未安装，实际执行时会提示手动安装");
        return Ok(());
    }

    bail!(
        "未检测到 MacPorts。请从 https://www.macports.org/install.php 下载与当前 macOS 版本匹配的 pkg 安装；\
         安装后重新运行本工具。MacPorts 通常没有可靠的纯命令行静默安装方式。"
    )
}

pub fn install_tool(manager: PackageManager, tool: Tool) -> Result<()> {
    match manager {
        PackageManager::Brew => install_with_brew(manager, tool)?,
        PackageManager::Port => install_with_port(manager, tool)?,
        _ => bail!("包管理器 {} 不支持 macOS", manager.label()),
    }

    utils::success(&format!(
        "{}（{}）安装完成",
        tool.display_name(),
        manager.label()
    ));
    Ok(())
}

fn install_with_brew(manager: PackageManager, tool: Tool) -> Result<()> {
    let package = manager.package_name(tool, tools::java_version());

    utils::step(&format!(
        "安装 {}（Homebrew: {package}）",
        tool.display_name()
    ));
    if matches!(tool, Tool::Java) {
        utils::run_command("brew", &["install", "--cask", package])?;
    } else {
        utils::run_command("brew", &["install", package])?;
    }
    verify(tool)
}

fn install_with_port(manager: PackageManager, tool: Tool) -> Result<()> {
    let port = manager.package_name(tool, tools::java_version());
    utils::step(&format!("安装 {}（MacPorts: {port}）", tool.display_name()));
    utils::run_command("sudo", &["port", "install", port])?;
    verify(tool)
}

fn verify(tool: Tool) -> Result<()> {
    if is_dry_run() {
        return Ok(());
    }

    match tool {
        Tool::Go => utils::run_command("go", &["version"])?,
        Tool::Java => utils::run_command("java", &["-version"])?,
        Tool::Node => {
            utils::run_command("node", &["-v"])?;
            utils::run_command("npm", &["-v"])?;
        }
        Tool::Python => {
            utils::run_command("python3", &["--version"])?;
        }
        Tool::Rust => {
            utils::run_command("rustc", &["--version"])?;
            utils::run_command("cargo", &["--version"])?;
        }
    }
    Ok(())
}
