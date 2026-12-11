use crate::tools::Tool;
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

/// 用户可选择的包管理器。
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageManager {
    /// macOS：Homebrew
    Brew,
    /// macOS：MacPorts
    Port,
    /// Windows：winget
    Winget,
    /// Windows：Scoop
    Scoop,
    /// Windows：Chocolatey
    Chocolatey,
}

impl PackageManager {
    pub fn id(self) -> &'static str {
        match self {
            PackageManager::Brew => "brew",
            PackageManager::Port => "port",
            PackageManager::Winget => "winget",
            PackageManager::Scoop => "scoop",
            PackageManager::Chocolatey => "chocolatey",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PackageManager::Brew => "Homebrew",
            PackageManager::Port => "MacPorts",
            PackageManager::Winget => "winget",
            PackageManager::Scoop => "Scoop",
            PackageManager::Chocolatey => "Chocolatey",
        }
    }

    pub fn executable(self) -> &'static str {
        match self {
            PackageManager::Brew => "brew",
            PackageManager::Port => "port",
            PackageManager::Winget => "winget",
            PackageManager::Scoop => "scoop",
            PackageManager::Chocolatey => "choco",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            PackageManager::Brew => "macOS 主流包管理器，可自动安装",
            PackageManager::Port => "macOS 包管理器，需预先安装且可能需要管理员权限",
            PackageManager::Winget => "Windows 10/11 内置，推荐",
            PackageManager::Scoop => "用户级安装，无需管理员权限",
            PackageManager::Chocolatey => "老牌 Windows 包管理器，部分包需要管理员权限",
        }
    }

    pub fn is_macos(self) -> bool {
        matches!(self, PackageManager::Brew | PackageManager::Port)
    }

    pub fn is_windows(self) -> bool {
        matches!(
            self,
            PackageManager::Winget | PackageManager::Scoop | PackageManager::Chocolatey
        )
    }

    pub fn default_for_current_os() -> Self {
        #[cfg(target_os = "windows")]
        {
            PackageManager::Winget
        }
        #[cfg(not(target_os = "windows"))]
        {
            PackageManager::Brew
        }
    }

    pub fn available_on_current_os() -> Vec<Self> {
        #[cfg(target_os = "windows")]
        {
            vec![
                PackageManager::Winget,
                PackageManager::Scoop,
                PackageManager::Chocolatey,
            ]
        }
        #[cfg(not(target_os = "windows"))]
        {
            vec![PackageManager::Brew, PackageManager::Port]
        }
    }

    /// 该管理器安装某个语言时使用的包名，页面展示与实际安装共用同一份映射。
    pub fn package_name(self, tool: Tool, java_version: u32) -> &'static str {
        match (self, tool) {
            (PackageManager::Brew, Tool::Go) => "go",
            (PackageManager::Brew, Tool::Java) => match java_version {
                17 => "temurin@17",
                25 => "temurin@25",
                _ => "temurin@21",
            },
            (PackageManager::Brew, Tool::Node) => "node",
            (PackageManager::Brew, Tool::Python) => "python@3.12",
            (PackageManager::Brew, Tool::Rust) => "rust",

            (PackageManager::Port, Tool::Go) => "go",
            (PackageManager::Port, Tool::Java) => match java_version {
                17 => "openjdk17",
                25 => "openjdk25",
                _ => "openjdk21",
            },
            (PackageManager::Port, Tool::Node) => "nodejs",
            (PackageManager::Port, Tool::Python) => "python312",
            (PackageManager::Port, Tool::Rust) => "rust",

            (PackageManager::Winget, Tool::Go) => "GoLang.Go",
            (PackageManager::Winget, Tool::Java) => match java_version {
                17 => "EclipseAdoptium.Temurin.17.JDK",
                25 => "EclipseAdoptium.Temurin.25.JDK",
                _ => "EclipseAdoptium.Temurin.21.JDK",
            },
            (PackageManager::Winget, Tool::Node) => "OpenJS.NodeJS.LTS",
            (PackageManager::Winget, Tool::Python) => "Python.Python.3.12",
            (PackageManager::Winget, Tool::Rust) => "Rustlang.Rustup",

            (PackageManager::Scoop, Tool::Go) => "go",
            (PackageManager::Scoop, Tool::Java) => match java_version {
                17 => "temurin17-jdk",
                25 => "temurin25-jdk",
                _ => "temurin21-jdk",
            },
            (PackageManager::Scoop, Tool::Node) => "nodejs-lts",
            (PackageManager::Scoop, Tool::Python) => "python312",
            (PackageManager::Scoop, Tool::Rust) => "rustup",

            (PackageManager::Chocolatey, Tool::Go) => "golang",
            (PackageManager::Chocolatey, Tool::Java) => match java_version {
                17 => "Temurin17",
                25 => "Temurin",
                _ => "Temurin21",
            },
            (PackageManager::Chocolatey, Tool::Node) => "nodejs-lts",
            (PackageManager::Chocolatey, Tool::Python) => "python3",
            (PackageManager::Chocolatey, Tool::Rust) => "rustup.install",
        }
    }

    /// 页面展示用的安装命令；与 package_name 共用同一份包名映射。
    pub fn install_command(self, tool: Tool, java_version: u32) -> String {
        let package = self.package_name(tool, java_version);
        match self {
            PackageManager::Brew if tool == Tool::Java => format!("brew install --cask {package}"),
            PackageManager::Brew => format!("brew install {package}"),
            PackageManager::Port => format!("sudo port install {package}"),
            PackageManager::Winget => format!(
                "winget install --id {package} --exact --accept-package-agreements --accept-source-agreements --disable-interactivity"
            ),
            PackageManager::Scoop => format!("scoop install {package}"),
            PackageManager::Chocolatey => format!("choco install {package} -y"),
        }
    }

    /// 页面展示与卸载执行共用的卸载命令映射，与 package_name 保持一致。
    pub fn uninstall_command(self, tool: Tool, java_version: u32) -> String {
        let package = self.package_name(tool, java_version);
        match self {
            PackageManager::Brew if tool == Tool::Java => {
                format!("brew uninstall --cask {package}")
            }
            PackageManager::Brew => format!("brew uninstall {package}"),
            PackageManager::Port => format!("sudo port uninstall {package}"),
            PackageManager::Winget => {
                format!("winget uninstall --id {package} --exact --disable-interactivity")
            }
            PackageManager::Scoop => format!("scoop uninstall {package}"),
            PackageManager::Chocolatey => format!("choco uninstall {package} -y"),
        }
    }

    pub fn parse_id(value: &str) -> Option<Self> {
        match value {
            "brew" => Some(PackageManager::Brew),
            "port" => Some(PackageManager::Port),
            "winget" => Some(PackageManager::Winget),
            "scoop" => Some(PackageManager::Scoop),
            "chocolatey" => Some(PackageManager::Chocolatey),
            _ => None,
        }
    }
}
