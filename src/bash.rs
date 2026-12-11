//! 为 SDKMAN! 提供 Bash 4+。
//!
//! macOS 自带的 `/bin/bash` 固定为 3.2，而 SDKMAN! 安装脚本与 `sdk` 命令
//! 依赖 Bash 4+ 特性（关联数组等）。Homebrew 在 macOS 13 及更早版本被判为
//! Tier 3，没有预编译 bottle，`brew install bash` 会从被墙的
//! raw.githubusercontent.com 拉源码编译，极慢且易失败。
//!
//! 本模块的策略：
//! 1. 先找系统里已存在的 Bash 4+（Homebrew / PATH）；
//! 2. 找不到时从 conda-forge 国内镜像下载预编译的 bash + readline + ncurses
//!    到 `~/.devkit/bash/<arch>`，生成一个自包含的启动脚本返回给调用方。
//!
//! 启动脚本会设置 DYLD_LIBRARY_PATH 指向本地 lib，再 exec 真正的 bash，
//! 因此调用方只需拿到一个可执行路径，无需关心动态库环境。

use crate::utils;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// conda-forge 国内镜像，按可用性与稳定性排序；首个可用即返回。
const CONDA_MIRRORS: [&str; 3] = [
    "https://mirrors.nju.edu.cn/anaconda/cloud/conda-forge",
    "https://mirrors.ustc.edu.cn/anaconda/cloud/conda-forge",
    "https://conda.anaconda.org/conda-forge",
];

/// 每个架构对应的固定包版本（经实测可独立运行）。
struct CondaPkgs {
    subdir: &'static str,
    bash: &'static str,
    readline: &'static str,
    ncurses: &'static str,
}

fn pkgs_for(arch: &str) -> Option<CondaPkgs> {
    match arch {
        "x86_64" => Some(CondaPkgs {
            subdir: "osx-64",
            bash: "bash-5.1.16-h3a3b684_0.tar.bz2",
            readline: "readline-8.1.2-h3899abd_0.tar.bz2",
            ncurses: "ncurses-6.3-he49afe7_0.tar.bz2",
        }),
        "arm64" => Some(CondaPkgs {
            subdir: "osx-arm64",
            bash: "bash-5.1.16-h9f973b2_0.tar.bz2",
            readline: "readline-8.1.2-h46ed386_0.tar.bz2",
            ncurses: "ncurses-6.3-hc470f4d_0.tar.bz2",
        }),
        _ => None,
    }
}

/// 从 `bash --version` 输出解析主版本号。
pub fn major_version(output: &str) -> Option<u32> {
    let rest = output.split("version ").nth(1)?;
    rest.trim().split('.').next()?.trim().parse::<u32>().ok()
}

fn version_at(bash: &str) -> Option<u32> {
    let output = std::process::Command::new(bash)
        .arg("--version")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    major_version(&String::from_utf8_lossy(&output.stdout))
}

fn is_bash4(bash: &str) -> bool {
    version_at(bash).is_some_and(|major| major >= 4)
}

/// 系统里已存在的 Bash 4+（Homebrew 或 PATH）。
fn system_bash4() -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Some(mac) = crate::platform::mac_info() {
        candidates.push(format!("{}/bin/bash", mac.brew_prefix));
    }
    candidates.push("/usr/local/bin/bash".to_string());
    candidates.push("/opt/homebrew/bin/bash".to_string());
    candidates.push("bash".to_string());
    candidates.into_iter().find(|path| is_bash4(path))
}

fn devkit_bash_dir() -> Option<PathBuf> {
    let arch = crate::platform::mac_info()?.arch;
    utils::home_dir().ok().map(|home| {
        home.join(".devkit")
            .join("bash")
            .join(if arch == "arm64" { "arm64" } else { "x86_64" })
    })
}

/// 已下载好的 devkit bash 启动脚本。
fn cached_bash() -> Option<String> {
    let dir = devkit_bash_dir()?;
    let shim = dir.join("bin").join("bash");
    if shim.is_file() && is_bash4(&shim.to_string_lossy()) {
        return Some(shim.to_string_lossy().into_owned());
    }
    None
}

fn download_package(base: &str, subdir: &str, filename: &str, dest: &Path) -> Result<()> {
    let url = format!("{base}/{subdir}/{filename}");
    utils::info(&format!("下载预编译 bash 依赖：{url}"));
    utils::download_file(&url, dest).with_context(|| format!("无法从 {url} 下载，尝试下一个镜像"))
}

/// 从 conda-forge 下载预编译 bash 及依赖，生成自包含启动脚本。
fn install_devkit_bash() -> Result<String> {
    let arch = crate::platform::mac_info()
        .map(|mac| mac.arch.to_string())
        .unwrap_or_else(|| "x86_64".to_string());
    let pkgs = pkgs_for(&arch).ok_or_else(|| anyhow::anyhow!("不支持的架构：{arch}"))?;
    let dir = devkit_bash_dir().ok_or_else(|| anyhow::anyhow!("无法确定用户目录"))?;
    let cache = dir.join("cache");
    let lib = dir.join("lib");
    let real_bin = dir.join("bin").join("bash-real");
    std::fs::create_dir_all(&cache)?;
    std::fs::create_dir_all(&lib)?;
    std::fs::create_dir_all(dir.join("bin"))?;

    // conda 解压出来的真二进制就是 bin/bash；先把它改名为 bash-real，
    // 再用同名 shim 接管，保证调用方拿到的 `bin/bash` 自带 DYLD 环境。
    let extracted = dir.join("bin").join("bash");
    if !real_bin.is_file() {
        let mut last_error = None;
        for mirror in CONDA_MIRRORS {
            let mut ok = true;
            for file in [pkgs.bash, pkgs.readline, pkgs.ncurses] {
                let archive = cache.join(file);
                if let Err(err) = download_package(mirror, pkgs.subdir, file, &archive) {
                    last_error = Some(err);
                    ok = false;
                    break;
                }
                // 系统 tar 支持 bz2（macOS bsdtar / GNU tar 均可）。
                if let Err(err) = utils::run_command(
                    "tar",
                    &[
                        "-xjf",
                        &archive.to_string_lossy(),
                        "-C",
                        &dir.to_string_lossy(),
                    ],
                ) {
                    last_error = Some(err.context(format!("解压 {file} 失败")));
                    ok = false;
                    break;
                }
            }
            if extracted.is_file() {
                // 上次失败可能留下了 shim（同名 bash），先把 shim 清掉再改名，
                // 确保这里移动的是 conda 解压出的真二进制。
                if let Ok(content) = std::fs::read_to_string(&extracted)
                    && content.starts_with("#!/bin/sh")
                {
                    let _ = std::fs::remove_file(&extracted);
                }
                if let Err(err) = std::fs::rename(&extracted, &real_bin) {
                    last_error = Some(anyhow::Error::from(err).context("重命名 bash 二进制失败"));
                    ok = false;
                }
            }
            if ok && real_bin.is_file() {
                break;
            }
        }
        if !real_bin.is_file() {
            return Err(last_error
                .unwrap_or_else(|| anyhow::anyhow!("下载预编译 bash 失败，请检查网络后重试")));
        }
    }

    // 生成一个设置 DYLD_LIBRARY_PATH 的 shim，调用方拿到的路径可直接当 bash 用。
    let shim = extracted;
    let script = format!(
        "#!/bin/sh\nDIR='{}'\nDYLD_LIBRARY_PATH=\"$DIR/lib${{DYLD_LIBRARY_PATH:+:$DYLD_LIBRARY_PATH}}\"\nexport DYLD_LIBRARY_PATH\nexec \"$DIR/bin/bash-real\" \"$@\"\n",
        dir.display()
    );
    std::fs::write(&shim, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&shim)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&shim, perms)?;
    }
    utils::success(&format!("Bash 4+ 已就绪：{}", shim.display()));
    Ok(shim.to_string_lossy().into_owned())
}

/// 返回一个可用于 SDKMAN! 的 Bash 4+ 可执行路径。
pub fn sdkman_bash() -> Result<String> {
    if let Some(path) = system_bash4() {
        return Ok(path);
    }
    if let Some(path) = cached_bash() {
        return Ok(path);
    }
    if !cfg!(target_os = "macos") {
        bail!("未找到 Bash 4+，请先安装 Bash 4 或更高版本");
    }
    utils::step("SDKMAN! 需要 Bash 4+，系统 bash 版本过低；改用国内镜像的预编译 bash");
    if utils::is_dry_run() {
        let hint = devkit_bash_dir()
            .map(|dir| dir.join("bin").join("bash").to_string_lossy().into_owned())
            .unwrap_or_else(|| "~/.devkit/bash/<arch>/bin/bash".to_string());
        utils::info(&format!("[dry-run] 将下载预编译 bash 到 {hint}"));
        return Ok(hint);
    }
    install_devkit_bash()
}

#[cfg(test)]
mod tests {
    #[test]
    fn major_version_parses_various_formats() {
        assert_eq!(
            super::major_version("GNU bash, version 5.2.26(1)-release (x86_64-apple-darwin22)"),
            Some(5)
        );
        assert_eq!(
            super::major_version("GNU bash, version 3.2.57(1)-release"),
            Some(3)
        );
        assert_eq!(super::major_version("not a bash output"), None);
    }

    #[test]
    fn both_macos_arches_have_packages() {
        assert!(super::pkgs_for("x86_64").is_some());
        assert!(super::pkgs_for("arm64").is_some());
        assert!(super::pkgs_for("linux").is_none());
    }
}
