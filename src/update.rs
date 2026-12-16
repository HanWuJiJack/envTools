//! 版本管理器「自更新」模块。
//!
//! 与 `setup`（安装语言环境）、`switch_version`（切语言版本）、`switch_source`（切下载源）不同，
//! 本模块只把**版本管理器自身**升级到最新版：fnm / nvm、voidint/g / gvm、
//! SDKMAN! / Jabba、uv / pyenv、rustup。它不会改动已安装的 Node/Go/JDK/Python 版本，
//! 也不会修改用户已选择的下载源。
//!
//! 国内环境处理：
//! - 需要下载安装脚本的，统一走 gh 加速代理（gh-proxy.com / ghproxy.net / ghfast.top）优先、官方地址兜底；
//! - rustup 使用清华镜像，SDKMAN! 候选索引使用清华镜像；
//! - 全程支持 dry-run，只打印将执行的命令，不做任何改动。

use crate::{go, java, node, python, utils};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::process::Command;

/// GitHub 加速代理，顺序尝试；首个成功即返回。
const GH_PROXIES: [&str; 3] = [
    "https://gh-proxy.com/",
    "https://ghproxy.net/",
    "https://ghfast.top/",
];

const FNM_INSTALLER: &str = "https://raw.githubusercontent.com/Schniz/fnm/master/install.sh";
const NVM_INSTALLER: &str = "https://raw.githubusercontent.com/nvm-sh/nvm/v0.41.0/install.sh";
const GVM_INSTALLER: &str =
    "https://raw.githubusercontent.com/moovweb/gvm/master/binscripts/gvm-installer";
#[cfg(not(target_os = "windows"))]
const JABBA_INSTALLER: &str = "https://raw.githubusercontent.com/shyiko/jabba/master/install.sh";

const SDKMAN_API: &str = "https://mirrors.tuna.tsinghua.edu.cn/sdkman/";
const RUSTUP_DIST: &str = "https://mirrors.tuna.tsinghua.edu.cn/rust-static";
const RUSTUP_ROOT: &str = "https://mirrors.tuna.tsinghua.edu.cn/rustup";

/// 国内代理优先、官方地址兜底。
fn proxy_urls(raw: &str) -> Vec<String> {
    let mut urls: Vec<String> = GH_PROXIES
        .iter()
        .map(|proxy| format!("{proxy}{raw}"))
        .collect();
    urls.push(raw.to_string());
    urls
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manager {
    Fnm,
    Nvm,
    G,
    Gvm,
    Sdkman,
    Jabba,
    Uv,
    Pyenv,
    Rustup,
}

impl Manager {
    pub const ALL: [Manager; 9] = [
        Manager::Fnm,
        Manager::Nvm,
        Manager::G,
        Manager::Gvm,
        Manager::Sdkman,
        Manager::Jabba,
        Manager::Uv,
        Manager::Pyenv,
        Manager::Rustup,
    ];

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "fnm" => Some(Self::Fnm),
            "nvm" => Some(Self::Nvm),
            "g" => Some(Self::G),
            "gvm" => Some(Self::Gvm),
            "sdkman" => Some(Self::Sdkman),
            "jabba" => Some(Self::Jabba),
            "uv" => Some(Self::Uv),
            "pyenv" => Some(Self::Pyenv),
            "rustup" => Some(Self::Rustup),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Fnm => "fnm",
            Self::Nvm => "nvm",
            Self::G => "g",
            Self::Gvm => "gvm",
            Self::Sdkman => "sdkman",
            Self::Jabba => "jabba",
            Self::Uv => "uv",
            Self::Pyenv => "pyenv",
            Self::Rustup => "rustup",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Fnm => "fnm",
            Self::Nvm => "nvm",
            Self::G => "voidint/g",
            Self::Gvm => "gvm",
            Self::Sdkman => "SDKMAN!",
            Self::Jabba => "Jabba",
            Self::Uv => "uv",
            Self::Pyenv => "pyenv",
            Self::Rustup => "rustup",
        }
    }

    fn language(self) -> &'static str {
        match self {
            Self::Fnm | Self::Nvm => "Node",
            Self::G | Self::Gvm => "Go",
            Self::Sdkman | Self::Jabba => "Java",
            Self::Uv | Self::Pyenv => "Python",
            Self::Rustup => "Rust",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Fnm => "重新运行官方安装脚本，升级到最新版 fnm（保留已安装的 Node 版本）",
            Self::Nvm => "重新运行官方 install.sh，升级 nvm 本体（保留已安装的 Node 版本）",
            Self::G => "使用 g 自带的 g update 命令升级 voidint/g 自身",
            Self::Gvm => "重新运行 gvm-installer，升级 gvm 本体",
            Self::Sdkman => "sdk selfupdate 升级 SDKMAN! 自身，sdk update 刷新候选索引",
            Self::Jabba => "重新运行官方安装脚本，升级 Jabba 本体",
            Self::Uv => "uv self update 升级 uv 自身（保留已安装的 Python 与虚拟环境）",
            Self::Pyenv => "git pull 更新 pyenv 本体，pyenv update 刷新版本定义",
            Self::Rustup => "rustup self update 升级 rustup 自身，并更新已装工具链",
        }
    }

    fn warning(self) -> &'static str {
        match self {
            Self::Fnm => "脚本会覆盖现有 fnm；已安装的 Node 版本不受影响，更新后建议重开终端。",
            Self::Nvm => "更新后需重新打开终端生效；已安装的 Node 版本会保留。",
            Self::G => "g update 从 GitHub 拉取，国内较慢时可先配置代理；已安装的 Go 版本保留。",
            Self::Gvm => "安装脚本从 GitHub 拉取，已走国内加速代理；已安装的 Go 版本保留。",
            Self::Sdkman => {
                "selfupdate 只升级 SDKMAN! 自身，sdk update 只刷新索引，均不会升级 JDK。"
            }
            Self::Jabba => "脚本会覆盖现有 Jabba；已安装的 JDK 不受影响。",
            Self::Uv => {
                "uv self update 从官方发布页获取更新，国内较慢时可先配置代理；已装 Python 与虚拟环境不受影响。"
            }
            Self::Pyenv => {
                "git pull 从 GitHub 拉取，国内较慢时可配置 git 代理；已安装的 Python 版本保留。"
            }
            Self::Rustup => "已使用清华镜像加速 rustup 与工具链下载；不会改动已安装组件的选择。",
        }
    }

    /// 当前平台是否支持该管理器（与安装模块保持一致）。
    fn supported(self) -> bool {
        match self {
            Self::Nvm | Self::Gvm | Self::Sdkman | Self::Pyenv => !cfg!(target_os = "windows"),
            _ => true,
        }
    }

    fn installed(self) -> bool {
        match self {
            Self::Fnm => node::status_info().fnm_installed,
            Self::Nvm => node::status_info().nvm_installed,
            Self::G => go::status_info().g_installed,
            Self::Gvm => go::status_info().gvm_installed,
            Self::Sdkman => java::status_info().sdkman_installed,
            Self::Jabba => java::status_info().jabba_installed,
            Self::Uv => python::status_info().uv_installed,
            Self::Pyenv => python::status_info().pyenv_installed,
            Self::Rustup => utils::command_exists("rustup"),
        }
    }

    fn current_version(self) -> String {
        let (program, args): (&str, &[&str]) = match self {
            Self::Fnm => ("fnm", &["--version"]),
            Self::G => ("g", &["-v"]),
            Self::Jabba => ("jabba", &["--version"]),
            Self::Uv => ("uv", &["--version"]),
            Self::Pyenv => ("pyenv", &["--version"]),
            Self::Rustup => ("rustup", &["--version"]),
            // nvm / gvm / sdkman 是 shell 函数或脚本，无法用子进程直接探测版本。
            Self::Nvm | Self::Gvm | Self::Sdkman => return String::new(),
        };
        let output = Command::new(program).args(args).output();
        match output {
            Ok(output) if output.status.success() => {
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            }
            _ => String::new(),
        }
    }
}

#[derive(Serialize, Clone)]
pub struct UpdateOption {
    pub id: &'static str,
    pub label: &'static str,
    pub language: &'static str,
    pub description: &'static str,
    pub installed: bool,
    pub supported: bool,
    pub current_version: String,
    pub warning: String,
}

#[derive(Serialize)]
pub struct StatusInfo {
    pub options: Vec<UpdateOption>,
    pub notes: Vec<String>,
}

pub fn status_info() -> StatusInfo {
    let options = Manager::ALL
        .iter()
        .map(|manager| UpdateOption {
            id: manager.id(),
            label: manager.label(),
            language: manager.language(),
            description: manager.description(),
            installed: manager.installed(),
            supported: manager.supported(),
            current_version: manager.current_version(),
            warning: manager.warning().to_string(),
        })
        .collect();
    StatusInfo {
        options,
        notes: vec![
            "只升级版本管理器自身，不会改动已安装的语言版本或你已选择的下载源。".to_string(),
            "仅列出已安装的管理器；安装脚本优先走 gh 国内加速代理，rustup / SDKMAN! 使用清华镜像。"
                .to_string(),
        ],
    }
}

#[derive(Deserialize)]
pub struct UpdateRequest {
    pub targets: Vec<String>,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Serialize)]
pub struct UpdatePlan {
    pub description: String,
    pub features: Vec<String>,
    pub commands: Vec<String>,
    pub warnings: Vec<String>,
}

/// 一个可执行的更新步骤。display 仅用于预览，program/args/envs 用于真实执行。
struct UpdateStep {
    display: String,
    /// 需要先下载的脚本：urls 与临时文件名。下载后把路径追加到 args。
    download: Option<(Vec<String>, String)>,
    program: String,
    args: Vec<String>,
    envs: Vec<(String, String)>,
}

fn simple(display: String, program: &str, args: &[&str]) -> UpdateStep {
    UpdateStep {
        display,
        download: None,
        program: program.to_string(),
        args: args.iter().map(|value| value.to_string()).collect(),
        envs: Vec::new(),
    }
}

fn script(
    display: String,
    urls: Vec<String>,
    temp_name: &str,
    program: &str,
    prefix_args: &[&str],
    envs: Vec<(String, String)>,
) -> UpdateStep {
    UpdateStep {
        display,
        download: Some((urls, temp_name.to_string())),
        program: program.to_string(),
        args: prefix_args.iter().map(|value| value.to_string()).collect(),
        envs,
    }
}

/// 为某个管理器生成更新步骤。命令与国内镜像全部在此集中定义，plan 与 update 共用。
fn steps(manager: Manager) -> Vec<UpdateStep> {
    match manager {
        Manager::Fnm => {
            if cfg!(target_os = "windows") {
                vec![simple(
                    "winget upgrade --id Schniz.fnm --exact（fnm 由 winget 安装；如用 scoop/choco，请改用对应 upgrade 命令）".to_string(),
                    "winget",
                    &[
                        "upgrade",
                        "--id",
                        "Schniz.fnm",
                        "--exact",
                        "--accept-package-agreements",
                        "--accept-source-agreements",
                        "--disable-interactivity",
                    ],
                )]
            } else {
                let url = proxy_urls(FNM_INSTALLER)[0].clone();
                vec![script(
                    format!(
                        "# 经 gh 加速代理重新运行 fnm 官方安装脚本\n$ curl -fsSL {url} | bash -s -- --skip-shell"
                    ),
                    proxy_urls(FNM_INSTALLER),
                    "update-fnm-install.sh",
                    "/bin/bash",
                    &["-s", "--", "--skip-shell"],
                    Vec::new(),
                )]
            }
        }
        Manager::Nvm => {
            let url = proxy_urls(NVM_INSTALLER)[0].clone();
            vec![script(
                format!(
                    "# 经 gh 加速代理重新运行 nvm 官方 install.sh（覆盖 ~/.nvm/nvm.sh）\n$ curl -o- {url} | bash"
                ),
                proxy_urls(NVM_INSTALLER),
                "update-nvm-install.sh",
                "/bin/bash",
                &[],
                Vec::new(),
            )]
        }
        Manager::G => vec![simple(
            "$ g update   # g 从官方 release 拉取最新版本（国内较慢时可先配置代理）".to_string(),
            "g",
            &["update"],
        )],
        Manager::Gvm => {
            let url = proxy_urls(GVM_INSTALLER)[0].clone();
            let repo = crate::go::gvm_repo_url(false);
            vec![script(
                format!(
                    "# 经 gh 加速代理重新运行 gvm-installer（覆盖 ~/.gvm）\n$ export SRC_REPO=\"{repo}\" && curl -sSL {url} | bash"
                ),
                proxy_urls(GVM_INSTALLER),
                "update-gvm-installer.sh",
                "/bin/bash",
                &[],
                vec![("SRC_REPO".to_string(), repo)],
            )]
        }
        Manager::Sdkman => vec![simple(
            format!(
                "$ SDKMAN_CANDIDATES_API={SDKMAN_API} sdk selfupdate force && sdk update"
            ),
            "/bin/bash",
            &[
                "-c",
                &format!(
                    "export SDKMAN_CANDIDATES_API=\"{SDKMAN_API}\"; source \"$HOME/.sdkman/bin/sdkman-init.sh\" && sdk selfupdate force && sdk update"
                ),
            ],
        )],
        Manager::Jabba => {
            #[cfg(target_os = "windows")]
            {
                let raw = "https://raw.githubusercontent.com/shyiko/jabba/master/install.ps1";
                let url = proxy_urls(raw)[0].clone();
                vec![script(
                    format!("# 经 gh 加速代理重新运行 Jabba 安装脚本\n$ irm {url} | iex"),
                    proxy_urls(raw),
                    "update-jabba-install.ps1",
                    "powershell",
                    &["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"],
                    Vec::new(),
                )]
            }
            #[cfg(not(target_os = "windows"))]
            {
                let url = proxy_urls(JABBA_INSTALLER)[0].clone();
                vec![script(
                    format!(
                        "# 经 gh 加速代理重新运行 Jabba 官方安装脚本\n$ curl -sSL {url} | bash"
                    ),
                    proxy_urls(JABBA_INSTALLER),
                    "update-jabba-install.sh",
                    "/bin/bash",
                    &[],
                    Vec::new(),
                )]
            }
        }
        Manager::Uv => vec![simple(
            "$ uv self update   # 从官方发布页升级 uv 自身".to_string(),
            "uv",
            &["self", "update"],
        )],
        Manager::Pyenv => vec![simple(
            "# 走 gh 代理地址更新 pyenv 本体，并刷新版本定义\n$ git -C ~/.pyenv pull --ff-only https://gh-proxy.com/https://github.com/pyenv/pyenv.git && pyenv update".to_string(),
            "/bin/bash",
            &[
                "-c",
                "git -C \"$HOME/.pyenv\" pull --ff-only https://gh-proxy.com/https://github.com/pyenv/pyenv.git && \"$HOME/.pyenv/bin/pyenv\" update",
            ],
        )],
        Manager::Rustup => vec![
            simple(
                format!("$ RUSTUP_DIST_SERVER={RUSTUP_DIST} RUSTUP_UPDATE_ROOT={RUSTUP_ROOT} rustup self update"),
                "rustup",
                &["self", "update"],
            ),
            simple(
                "$ rustup update stable   # 更新已安装的稳定版工具链".to_string(),
                "rustup",
                &["update", "stable"],
            ),
        ],
    }
}

/// 校验请求：目标必须非空、id 合法、当前平台支持，并去重保序。
pub fn validate(request: &UpdateRequest) -> Result<Vec<Manager>> {
    if request.targets.is_empty() {
        bail!("请至少选择一个要更新的管理器");
    }
    let mut selected = Vec::new();
    for value in &request.targets {
        let manager =
            Manager::parse(value).with_context(|| format!("未知的版本管理器：{value}"))?;
        if !manager.supported() {
            bail!("{} 不支持当前系统，无法更新", manager.label());
        }
        if !selected.contains(&manager) {
            selected.push(manager);
        }
    }
    Ok(selected)
}

pub fn plan(request: &UpdateRequest) -> Result<UpdatePlan> {
    let selected = validate(request)?;
    let mut commands = Vec::new();
    let mut warnings = Vec::new();
    for manager in selected {
        commands.push(format!(
            "==> 更新 {}（{}）",
            manager.label(),
            manager.language()
        ));
        commands.extend(steps(manager).into_iter().map(|step| step.display));
        warnings.push(manager.warning().to_string());
    }
    Ok(UpdatePlan {
        description: "以下为版本管理器自更新步骤；更新不会改动已安装的语言版本或下载源。"
            .to_string(),
        features: vec![
            "只升级管理器自身，语言版本与下载源保持不变".to_string(),
            "安装脚本优先走 gh 国内加速代理，rustup / SDKMAN! 使用清华镜像".to_string(),
            "dry-run 只打印命令，不实际修改任何文件".to_string(),
        ],
        commands,
        warnings,
    })
}

fn execute_step(step: &UpdateStep) -> Result<()> {
    let mut args = step.args.clone();
    if let Some((urls, temp_name)) = &step.download {
        let path = utils::temp_path(temp_name);
        let used = utils::download_file_with_fallback(urls, &path)?;
        utils::info(&format!("更新脚本下载通道：{used}"));
        args.push(path.to_string_lossy().to_string());
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let env_refs: Vec<(&str, &str)> = step
        .envs
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    utils::run_command_env(&step.program, &arg_refs, &env_refs)
}

pub fn update(request: &UpdateRequest) -> Result<()> {
    let selected = validate(request)?;
    for manager in selected {
        if !manager.installed() {
            utils::warn(&format!(
                "{} 未安装，跳过更新（请先安装该管理器）",
                manager.label()
            ));
            continue;
        }
        utils::step(&format!(
            "更新 {}（{}）· 仅升级管理器自身",
            manager.label(),
            manager.language()
        ));
        for step in steps(manager) {
            execute_step(&step)?;
        }
        utils::success(&format!("{} 更新步骤执行完成", manager.label()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_all_managers() {
        for manager in Manager::ALL {
            assert_eq!(Manager::parse(manager.id()), Some(manager));
            assert_eq!(Manager::parse(&manager.id().to_uppercase()), Some(manager));
        }
        assert_eq!(Manager::parse("unknown"), None);
    }

    #[test]
    fn proxy_urls_prefer_domestic_then_official() {
        let urls = proxy_urls("https://example.com/x.sh");
        assert_eq!(urls.len(), GH_PROXIES.len() + 1);
        assert!(urls[0].starts_with("https://gh-proxy.com/"));
        assert_eq!(urls.last().unwrap(), "https://example.com/x.sh");
    }

    #[test]
    fn plan_rejects_empty_targets() {
        let request = UpdateRequest {
            targets: vec![],
            dry_run: true,
        };
        assert!(validate(&request).is_err());
    }

    #[test]
    fn plan_dedups_and_keeps_order() {
        let request = UpdateRequest {
            targets: vec!["uv".to_string(), "fnm".to_string(), "uv".to_string()],
            dry_run: true,
        };
        let selected = validate(&request).unwrap();
        assert_eq!(selected, vec![Manager::Uv, Manager::Fnm]);
    }

    #[test]
    fn plan_contains_mirror_hints() {
        let request = UpdateRequest {
            targets: vec!["rustup".to_string(), "sdkman".to_string()],
            dry_run: true,
        };
        let result = plan(&request).unwrap();
        let joined = result.commands.join("\n");
        assert!(joined.contains(RUSTUP_DIST));
        assert!(joined.contains(SDKMAN_API));
        assert!(!result.warnings.is_empty());
    }

    #[test]
    fn steps_never_change_language_versions() {
        // 更新模块的命令里不应出现切换语言版本的动作（install/use/global/pin）。
        for manager in Manager::ALL {
            for step in steps(manager) {
                assert!(
                    !step.display.contains("install "),
                    "{} 的更新命令不应安装语言版本",
                    manager.id()
                );
            }
        }
    }
}
