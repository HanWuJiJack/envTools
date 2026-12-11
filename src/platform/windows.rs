use crate::manager::PackageManager;
use crate::tools::{self, Tool};
use crate::utils::{self, is_dry_run};
use anyhow::{Result, bail};

const SCOOP_INSTALL: &str = "iwr -useb get.scoop.sh | iex";
const CHOCO_INSTALL: &str = "Set-ExecutionPolicy Bypass -Scope Process -Force; \
    [System.Net.ServicePointManager]::SecurityProtocol = \
    [System.Net.ServicePointManager]::SecurityProtocol -bor 3072; \
    iex ((New-Object System.Net.WebClient).DownloadString('https://community.chocolatey.org/install.ps1'))";

pub fn install_prerequisites(manager: PackageManager) -> Result<()> {
    match manager {
        PackageManager::Winget => {
            if utils::command_exists("winget") {
                utils::info("winget 已可用，跳过");
                return Ok(());
            }
            bail!(
                "未检测到 winget。请确认系统为 Windows 10 1809+ / Windows 11，\
                 并安装 Microsoft Store 中的「应用安装程序（App Installer）」"
            )
        }
        PackageManager::Scoop => {
            if utils::command_exists("scoop") {
                utils::info("Scoop 已安装，跳过");
                return Ok(());
            }
            utils::step("安装 Scoop");
            utils::run_command(
                "powershell",
                &[
                    "-NoProfile",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-Command",
                    SCOOP_INSTALL,
                ],
            )?;
            utils::success("Scoop 安装完成");
        }
        PackageManager::Chocolatey => {
            if utils::command_exists("choco") {
                utils::info("Chocolatey 已安装，跳过");
                return Ok(());
            }
            utils::step("安装 Chocolatey");
            utils::run_command(
                "powershell",
                &[
                    "-NoProfile",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-Command",
                    CHOCO_INSTALL,
                ],
            )?;
            utils::success("Chocolatey 安装完成");
        }
        _ => bail!("包管理器 {} 不支持 Windows", manager.label()),
    }
    Ok(())
}

pub fn install_tool(manager: PackageManager, tool: Tool) -> Result<()> {
    match manager {
        PackageManager::Winget => install_with_winget(manager, tool)?,
        PackageManager::Scoop => install_with_scoop(manager, tool)?,
        PackageManager::Chocolatey => install_with_chocolatey(manager, tool)?,
        _ => bail!("包管理器 {} 不支持 Windows", manager.label()),
    }

    if !is_dry_run() {
        utils::info("新写入的 PATH 可能需要重新打开终端后生效；部分安装包可能需要管理员权限。");
    }
    utils::success(&format!(
        "{}（{}）安装完成",
        tool.display_name(),
        manager.label()
    ));
    Ok(())
}

fn install_with_winget(manager: PackageManager, tool: Tool) -> Result<()> {
    let id = manager.package_name(tool, tools::java_version());

    utils::step(&format!("安装 {}（winget: {id}）", tool.display_name()));
    utils::run_command(
        "winget",
        &[
            "install",
            "--id",
            id,
            "--exact",
            "--accept-package-agreements",
            "--accept-source-agreements",
            "--disable-interactivity",
        ],
    )?;
    verify(tool)
}

fn install_with_scoop(manager: PackageManager, tool: Tool) -> Result<()> {
    let package = manager.package_name(tool, tools::java_version());

    if matches!(tool, Tool::Java) {
        // Temurin 位于 java bucket；重复添加会报错，因此忽略该步骤的失败。
        utils::run_command_soft("scoop", &["bucket", "add", "java"]);
    }

    utils::step(&format!("安装 {}（Scoop: {package}）", tool.display_name()));
    utils::run_command("scoop", &["install", package])?;

    if matches!(tool, Tool::Rust) {
        utils::run_command_soft("rustup", &["default", "stable"]);
    }
    verify(tool)
}

fn install_with_chocolatey(manager: PackageManager, tool: Tool) -> Result<()> {
    let package = manager.package_name(tool, tools::java_version());

    utils::step(&format!(
        "安装 {}（Chocolatey: {package}）",
        tool.display_name()
    ));
    utils::run_command("choco", &["install", package, "-y"])?;

    if matches!(tool, Tool::Rust) {
        utils::run_command_soft("rustup", &["default", "stable"]);
    }
    verify(tool)
}

fn verify(tool: Tool) -> Result<()> {
    if is_dry_run() {
        return Ok(());
    }

    let (command, args) = match tool {
        Tool::Go => ("go", vec!["version"]),
        Tool::Java => ("java", vec!["-version"]),
        Tool::Node => ("node", vec!["-v"]),
        Tool::Python => ("python", vec!["--version"]),
        Tool::Rust => ("rustc", vec!["--version"]),
    };

    if utils::run_command_checked(command, &args) {
        utils::success(&format!("{command} 可用"));
    } else {
        utils::warn(&format!(
            "{command} 暂不可用，通常需要重新打开终端后才能在 PATH 中找到"
        ));
    }
    Ok(())
}
