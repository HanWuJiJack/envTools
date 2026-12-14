//! 卸载模块：主动卸载本工具安装过的开发语言、Node 工具链与 Homebrew。
//!
//! 明确排除 Xcode / Command Line Tools：卸载 Xcode 需要管理员权限与交互式确认，
//! 且 CLT 是 brew 的前置依赖，误删会破坏整个开发环境，因此不在可卸载列表中。
//! 卸载严格按用户主动勾选的目标执行，默认不选中任何项；dry-run 只打印命令与将删除的路径。

use crate::manager::PackageManager;
use crate::platform;
use crate::tools::{self, Tool};
use crate::utils::{self, is_dry_run};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 可卸载目标的稳定 id（前端传回时使用）。
pub const GO: &str = "go";
pub const JAVA: &str = "java";
pub const NODE: &str = "node";
pub const PYTHON: &str = "python";
pub const RUST: &str = "rust";
pub const FNM: &str = "fnm";
pub const NVM: &str = "nvm";
pub const NRM: &str = "nrm";
pub const GO_G: &str = "g";
pub const GO_GVM: &str = "gvm";
pub const SDKMAN: &str = "sdkman";
pub const JABBA: &str = "jabba";
pub const UV: &str = "uv";
pub const PYENV: &str = "pyenv";
pub const MAVEN: &str = "maven";
pub const BREW: &str = "brew";

/// devkit 写入 shell 配置的所有标记块，卸载时用于清理，避免残留失效的加载行。
const SHELL_BLOCKS: [(&str, &str); 15] = [
    ("# >>> devkit fnm >>>", "# <<< devkit fnm <<<"),
    ("# >>> devkit nvm >>>", "# <<< devkit nvm <<<"),
    (
        "# >>> devkit npm registry >>>",
        "# <<< devkit npm registry <<<",
    ),
    ("# >>> devkit brew >>>", "# <<< devkit brew <<<"),
    (
        "# >>> devkit brew shellenv >>>",
        "# <<< devkit brew shellenv <<<",
    ),
    ("# >>> devkit go g >>>", "# <<< devkit go g <<<"),
    ("# >>> devkit go gvm >>>", "# <<< devkit go gvm <<<"),
    ("# >>> devkit go env >>>", "# <<< devkit go env <<<"),
    (
        "# >>> devkit java sdkman >>>",
        "# <<< devkit java sdkman <<<",
    ),
    ("# >>> devkit java jabba >>>", "# <<< devkit java jabba <<<"),
    ("# >>> devkit java env >>>", "# <<< devkit java env <<<"),
    ("# >>> devkit python uv >>>", "# <<< devkit python uv <<<"),
    (
        "# >>> devkit python pyenv >>>",
        "# <<< devkit python pyenv <<<",
    ),
    ("# >>> devkit python env >>>", "# <<< devkit python env <<<"),
    ("# >>> devkit maven >>>", "# <<< devkit maven <<<"),
];

#[derive(Serialize, Clone)]
pub struct UninstallOption {
    pub id: &'static str,
    pub label: String,
    pub description: &'static str,
    pub category: &'static str,
    /// 所属语言（Node / Go / Java / Python / Rust）；系统级项目为空串。
    pub language: &'static str,
    pub installed: bool,
    pub warning: String,
}

#[derive(Serialize)]
pub struct StatusInfo {
    pub options: Vec<UninstallOption>,
    pub excluded: Vec<String>,
}

/// Homebrew 已安装包的卸载标识：`formula:git` / `cask:visual-studio-code`。
#[derive(Serialize, Clone)]
pub struct BrewPackage {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    /// 占用体积（字节），来自 `du -sk`。
    pub size_bytes: u64,
    /// 包目录（Cellar / Caskroom 下），用于在页面上展示将被删除的位置。
    pub path: String,
    /// 已安装且依赖它的其它包；非空表示卸载会连带影响它们。
    pub dependents: Vec<String>,
    /// 是否作为其它包的依赖被自动装上（用户并未主动安装）。
    pub installed_as_dependency: bool,
}

/// 版本管理器里已安装的某个语言版本，可与版本工具本体分开卸载。
#[derive(Serialize, Clone)]
pub struct InstalledVersion {
    /// 版本工具 id，如 nvm / fnm / g / sdkman。
    pub manager: String,
    pub manager_label: &'static str,
    /// 传给卸载命令的标识。
    pub version: String,
    /// 页面上显示的目录名。
    pub label: String,
    pub language: &'static str,
    /// 占用体积（字节）。
    pub size_bytes: u64,
    /// 版本目录路径。
    pub path: String,
    /// 是否为该版本管理器当前的默认版本（global / default），删除后环境会立刻失效。
    pub in_use: bool,
}

/// 可卸载的工具本体（版本管理器 / 包管理器 / 语言工具链）。
#[derive(Serialize, Clone)]
pub struct ToolItem {
    pub id: &'static str,
    pub label: String,
    pub description: &'static str,
    pub category: &'static str,
    pub language: &'static str,
    pub installed: bool,
    pub warning: String,
    pub size_bytes: u64,
    /// 卸载时会删除的路径（仅列出实际存在的）。
    pub paths: Vec<String>,
}

#[derive(Serialize)]
pub struct PackageStatus {
    pub brew_packages: Vec<BrewPackage>,
    pub versions: Vec<InstalledVersion>,
    pub tools: Vec<ToolItem>,
    /// 去重后的总占用：版本目录若已被工具本体目录覆盖则不重复计入。
    pub total_bytes: u64,
    pub scanned_at: u64,
    /// 扫描过程中的不完整之处（例如 brew 不可用），页面必须显式提示而不是静默展示空列表。
    pub warnings: Vec<String>,
    /// 主机终端与命令可达性预检结果，供页面在勾选前展示。
    pub preflight: PreflightInfo,
}

fn option(
    id: &'static str,
    label: &str,
    description: &'static str,
    category: &'static str,
    language: &'static str,
    installed: bool,
    warning: String,
) -> UninstallOption {
    UninstallOption {
        id,
        label: label.to_string(),
        description,
        category,
        language,
        installed,
        warning,
    }
}

fn fnm_binary_path() -> Option<PathBuf> {
    utils::home_dir()
        .ok()
        .map(|home| home.join(".local/bin/fnm"))
}

fn nvm_dir() -> Option<PathBuf> {
    utils::home_dir().ok().map(|home| home.join(".nvm"))
}

fn fnm_installed() -> bool {
    utils::command_exists("fnm") || fnm_binary_path().is_some_and(|path| path.is_file())
}

fn nvm_installed() -> bool {
    nvm_dir().is_some_and(|dir| dir.join("nvm.sh").is_file())
}

/// 优先用 PATH 里的 brew；PATH 不完整时回退到常见安装位置，
/// 避免在最小环境（如由 GUI 启动）里扫描静默返回空列表。
fn brew_program() -> PathBuf {
    if utils::command_exists("brew") {
        return PathBuf::from("brew");
    }
    for prefix in ["/opt/homebrew", "/usr/local"] {
        let candidate = Path::new(prefix).join("bin/brew");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("brew")
}

fn brew_installed() -> bool {
    platform::mac_info()
        .map(|mac| mac.brew_installed || mac.brew_on_path)
        .unwrap_or(false)
        || brew_program().is_file()
        || utils::command_exists("brew")
}

// ---------------------------------------------------------------------------
// 卸载前环境预检
// ---------------------------------------------------------------------------
// 服务进程通常由 GUI / 沙盒启动，PATH 极简，很多版本管理器命令（uv/fnm/jabba/g…）
// 都不在 PATH 上；而 nvm/gvm/sdkman/jabba 本身就是 shell 函数，必须在登录 shell 里
// source 配置后才能调用。这里先探测主机终端与命令可达性，再决定用哪种方式执行，
// 避免「command not found」让整个卸载任务在第一项就失败。

/// 主机终端信息：决定用哪个 shell、以什么模式执行命令。
#[derive(Debug, Clone, Serialize)]
pub struct ShellInfo {
    /// 可执行文件路径，如 /bin/zsh。
    pub program: String,
    /// 终端名，如 zsh / bash / powershell。
    pub name: String,
    /// 用户配置文件路径（用于提示，不主动改写）。
    pub profile: String,
    /// 综合用户工具目录后的 PATH（不修改进程全局环境，仅传给子进程）。
    pub path: String,
}

/// 单条命令的可达性。
#[derive(Debug, Clone, Serialize)]
pub struct CommandCheck {
    /// 命令名（同时用于生成卸载命令）。
    pub name: String,
    /// 展示名，如 SDKMAN! / voidint/g。
    pub label: String,
    /// 在主机登录 shell 中能否解析到。
    pub available: bool,
    /// 解析到的绝对路径或 shell 函数标记；不可用时有对应的兜底说明。
    pub detail: String,
    /// 命令不可达时的兜底方式（通常是直接删除已知目录）。
    pub fallback: String,
}

/// 卸载环境预检结果，供页面在执行前展示。
#[derive(Debug, Clone, Serialize)]
pub struct PreflightInfo {
    pub shell: ShellInfo,
    pub commands: Vec<CommandCheck>,
    /// 探测过程中发现的问题（例如 shell 配置缺失）。
    pub warnings: Vec<String>,
}

/// 读取主机登录 shell。优先级：$SHELL → 平台默认。
fn host_shell() -> (String, String) {
    let from_env = std::env::var("SHELL").unwrap_or_default();
    let program = if from_env.trim().is_empty() {
        if cfg!(target_os = "windows") {
            "powershell".to_string()
        } else if Path::new("/bin/zsh").is_file() {
            "/bin/zsh".to_string()
        } else {
            "/bin/bash".to_string()
        }
    } else {
        from_env
    };
    if cfg!(target_os = "windows") {
        return (program.clone(), "powershell".to_string());
    }
    let name = Path::new(&program)
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "bash".to_string());
    (program, name)
}

/// shell 的用户配置文件（仅用于提示）。
fn shell_profile(shell_name: &str) -> String {
    let home = utils::home_dir()
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "~".to_string());
    if shell_name.contains("zsh") {
        format!("{home}/.zshrc")
    } else if shell_name.contains("bash") {
        format!("{home}/.bashrc")
    } else if shell_name.contains("fish") {
        format!("{home}/.config/fish/config.fish")
    } else {
        format!("{home}/（当前 shell 的启动配置）")
    }
}

/// 版本管理器命令 → 展示名与「不可达时的兜底删除目录」。
/// 兜底目录与 package_status() 的扫描路径保持一致，只删已知目录，不做模糊匹配。
fn version_command_info(
    manager: &str,
    version: &str,
) -> Option<(&'static str, &'static str, String)> {
    let home = utils::home_dir().ok()?;
    let home_text = home.to_string_lossy().into_owned();
    let info = match manager {
        "fnm" => ("fnm", "fnm", format!("{home_text}/.fnm/node-versions")),
        "nvm" => ("nvm", "nvm", format!("{home_text}/.nvm/versions/node")),
        "g" => (
            "g",
            "voidint/g",
            format!("{home_text}/.g/versions/{version}"),
        ),
        "gvm" => ("gvm", "gvm", format!("{home_text}/.gvm/gos")),
        "sdkman" => (
            "sdk",
            "SDKMAN!",
            format!("{home_text}/.sdkman/candidates/java/{version}"),
        ),
        "jabba" => (
            "jabba",
            "Jabba",
            format!("{home_text}/.jabba/jdk/{version}"),
        ),
        "uv" => (
            "uv",
            "uv",
            format!("{home_text}/.local/share/uv/python（版本 {version}）"),
        ),
        "pyenv" => (
            "pyenv",
            "pyenv",
            format!("{home_text}/.pyenv/versions/{version}"),
        ),
        "rustup" => (
            "rustup",
            "rustup",
            format!("{home_text}/.rustup/toolchains/{version}"),
        ),
        _ => return None,
    };
    Some(info)
}

/// 综合用户工具目录后的 PATH：只前置，不移除系统路径；不修改进程全局环境。
fn augmented_path() -> String {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(home) = utils::home_dir() {
        for relative in [
            ".local/bin",
            ".cargo/bin",
            ".g/bin",
            ".jabba/bin",
            ".pyenv/bin",
            ".sdkman/bin",
            ".fnm",
            ".nvm/versions/node/current/bin",
            ".local/share/fnm",
        ] {
            let candidate = home.join(relative);
            if candidate.is_dir() {
                dirs.push(candidate);
            }
        }
    }
    for prefix in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let candidate = PathBuf::from(prefix);
        if candidate.is_dir() {
            dirs.push(candidate);
        }
    }
    let existing = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&existing) {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    env::join_paths(dirs)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|_| existing.to_string_lossy().into_owned())
}

/// 命令探测结果缓存：source 四个版本管理器脚本要 ~4 秒，
/// 而每次预览都会触发探测，缓存 10 秒可让连续勾选保持流畅。
type ProbeResult = (bool, String);
struct CachedProbe {
    at: Instant,
    names: Vec<String>,
    results: HashMap<String, ProbeResult>,
}
static COMMAND_CACHE: Mutex<Option<CachedProbe>> = Mutex::new(None);

/// 在主机登录 shell 中静态探测命令可达性。用 `command -v` 而非执行程序，
/// 既能识别二进制，也能识别 nvm/sdk/jabba 这类 shell 函数。
fn probe_commands(shell: &ShellInfo, names: &[String]) -> HashMap<String, ProbeResult> {
    if let Ok(cache) = COMMAND_CACHE.lock()
        && let Some(cached) = cache.as_ref()
        && cached.at.elapsed() < Duration::from_secs(10)
        && names.iter().all(|name| cached.names.contains(name))
    {
        return cached
            .results
            .iter()
            .filter(|(name, _)| names.contains(name))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
    }

    let mut results = HashMap::new();
    if names.is_empty() || cfg!(target_os = "windows") {
        for name in names {
            let found = utils::command_exists(name);
            let detail = if found {
                format!("在 PATH 中找到 {name}")
            } else {
                format!("PATH 中未找到 {name}")
            };
            results.insert(name.clone(), (found, detail));
        }
        return results;
    }

    // 用非交互登录 shell（-lc）：从服务/沙盒里启动的交互 shell（-i）会等待 stdin 而挂起；
    // -lc 不读 stdin，配合下面补齐的 PATH 与命令自带的 source 即可解析到全部工具。
    let flag = if shell.name.contains("fish") {
        "-l"
    } else {
        "-lc"
    };
    let checks: Vec<String> = names
        .iter()
        .map(|name| {
            format!(
                "__p=$(command -v {name} 2>/dev/null || true); if [ -n \"$__p\" ]; then printf '%s\\t%s\\n' {name} \"$__p\"; else printf '%s\\t-\\n' {name}; fi"
            )
        })
        .collect();
    // 显式 source 各版本管理器的初始化脚本：-lc 不读 ~/.zshrc，
    // 而 nvm/sdk/gvm/jabba 是 shell 函数，必须 source 后 command -v 才能识别。
    let preamble = r#"[ -s "$HOME/.nvm/nvm.sh" ] && \. "$HOME/.nvm/nvm.sh" 2>/dev/null || true
[ -s "$HOME/.sdkman/bin/sdkman-init.sh" ] && \. "$HOME/.sdkman/bin/sdkman-init.sh" 2>/dev/null || true
[ -s "$HOME/.gvm/scripts/gvm" ] && \. "$HOME/.gvm/scripts/gvm" 2>/dev/null || true
[ -s "$HOME/.jabba/jabba.sh" ] && \. "$HOME/.jabba/jabba.sh" 2>/dev/null || true
"#;
    let script = format!("{preamble} {{ {} ; }} 2>/dev/null", checks.join("; "));
    let output = Command::new(&shell.program)
        .arg(flag)
        .arg(&script)
        .env("PATH", &shell.path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map(|result| String::from_utf8_lossy(&result.stdout).into_owned());
    if let Ok(text) = output {
        for line in text.lines() {
            if let Some((name, value)) = line.split_once('\t') {
                let found = value != "-";
                let detail = if found {
                    format!("在 {} 中找到 {}", shell.name, value)
                } else {
                    format!("在 {} 的登录环境中未找到", shell.name)
                };
                results.insert(name.to_string(), (found, detail));
            }
        }
    }
    for name in names {
        results.entry(name.clone()).or_insert_with(|| {
            (
                utils::command_exists(name),
                format!("无法在 {} 的登录环境中探测", shell.name),
            )
        });
    }
    if let Ok(mut cache) = COMMAND_CACHE.lock() {
        *cache = Some(CachedProbe {
            at: Instant::now(),
            names: names.to_vec(),
            results: results.clone(),
        });
    }
    results
}

/// 构造 ShellInfo（探测主机终端 + 补齐 PATH）。
fn detect_shell() -> ShellInfo {
    let (program, name) = host_shell();
    let profile = shell_profile(&name);
    ShellInfo {
        program,
        name,
        profile,
        path: augmented_path(),
    }
}

/// 按给定的「命令 / 展示名 / 兜底说明」列表生成预检结果。
fn probe_environment(shell: &ShellInfo, needs: Vec<(String, String, String)>) -> PreflightInfo {
    let names: Vec<String> = needs.iter().map(|item| item.0.clone()).collect();
    let probed = probe_commands(shell, &names);
    let commands: Vec<CommandCheck> = needs
        .into_iter()
        .map(|(command, label, fallback)| {
            let (available, detail) = probed
                .get(&command)
                .cloned()
                .unwrap_or((false, "未知".to_string()));
            CommandCheck {
                name: command,
                label,
                available,
                detail,
                fallback,
            }
        })
        .collect();

    let mut warnings = Vec::new();
    if !commands.is_empty() {
        warnings.push(format!(
            "已检测主机终端：{}（{}），配置 {}；命令会在登录 shell 中执行，服务自身的简 PATH 会补齐用户工具目录。",
            shell.name, shell.program, shell.profile
        ));
    }
    for check in &commands {
        if !check.available {
            warnings.push(format!(
                "{}（{}）在当前终端不可直接调用：{}；执行时改用兜底：{}。",
                check.label, check.name, check.detail, check.fallback
            ));
        }
    }
    PreflightInfo {
        shell: shell.clone(),
        commands,
        warnings,
    }
}

/// 执行前预检：根据本次卸载项返回主机终端信息与所需命令的可达性。
pub fn preflight(validated: &ValidatedUninstall) -> PreflightInfo {
    let shell = detect_shell();
    let mut needs: Vec<(String, String, String)> = Vec::new();
    let mut add = |command: &str, label: &str, fallback: &str| {
        if !needs.iter().any(|item| item.0 == command) {
            needs.push((command.to_string(), label.to_string(), fallback.to_string()));
        }
    };
    for target in &validated.versions {
        if let Some((command, label, fallback)) =
            version_command_info(&target.manager, &target.version)
        {
            add(command, label, &fallback);
        }
    }
    if validated.manager == crate::manager::PackageManager::Brew
        || !validated.brew_packages.is_empty()
        || validated
            .targets
            .iter()
            .any(|id| [FNM, MAVEN].contains(&id.as_str()))
    {
        add("brew", "Homebrew", "跳过 Homebrew 命令，直接删除已知目录");
    }
    if validated.targets.contains(&NRM.to_string()) {
        add("npm", "npm", "仅清理 nrm 的 shell 配置块并提示手动卸载");
    }
    probe_environment(&shell, needs)
}

/// 卸载中心扫描时展示的全量环境预检（覆盖所有版本管理器）。
pub fn environment_status() -> PreflightInfo {
    let shell = detect_shell();
    let needs = [
        ("brew", "Homebrew", "跳过相关 Homebrew 命令"),
        ("npm", "npm", "跳过 npm 命令"),
        ("fnm", "fnm", "直接删除 ~/.fnm 目录"),
        ("nvm", "nvm", "直接删除 ~/.nvm/versions/node 下版本目录"),
        ("g", "voidint/g", "直接删除 ~/.g/versions 下版本目录"),
        ("gvm", "gvm", "直接删除 ~/.gvm/gos 下版本目录"),
        ("sdk", "SDKMAN!", "直接删除 ~/.sdkman/candidates 下版本目录"),
        ("jabba", "Jabba", "直接删除 ~/.jabba/jdk 下版本目录"),
        ("uv", "uv", "直接删除 ~/.local/share/uv/python 下版本目录"),
        ("pyenv", "pyenv", "直接删除 ~/.pyenv/versions 下版本目录"),
        (
            "rustup",
            "rustup",
            "直接删除 ~/.rustup/toolchains 下版本目录",
        ),
    ]
    .into_iter()
    .map(|(name, label, fallback)| (name.to_string(), label.to_string(), fallback.to_string()))
    .collect();
    probe_environment(&shell, needs)
}

/// 卸载页状态：列出可卸载项及是否已安装；Xcode / CLT 作为明确排除项展示。
pub fn status_info() -> StatusInfo {
    let java = tools::java_version();
    let brew_prefix = platform::mac_info()
        .map(|mac| mac.brew_prefix)
        .unwrap_or("/usr/local");
    // language 与 update 模块保持一致（Node / Go / Java / Python / Rust），供前端按当前语言过滤。
    // Homebrew 属于系统级包管理器，不归属任何语言，language 用空串。
    let options = vec![
        option(
            GO,
            "Go",
            "卸载 Go 工具链（go 命令与标准库）",
            "语言",
            "Go",
            utils::command_exists("go"),
            String::new(),
        ),
        option(
            JAVA,
            &format!("Java (Temurin {java})"),
            "卸载 Eclipse Temurin JDK，同时移除对应 cask / 包",
            "语言",
            "Java",
            utils::command_exists("java"),
            "若系统还有其它程序依赖 java，卸载后可能无法运行，请谨慎选择。".to_string(),
        ),
        option(
            NODE,
            "Node.js",
            "卸载 Node.js 运行时与 npm",
            "语言",
            "Node",
            utils::command_exists("node"),
            "通过 fnm / nvm 安装的 Node 版本不会随此选项删除，请单独卸载对应版本工具或手动清理版本目录。".to_string(),
        ),
        option(
            RUST,
            "Rust (rustup)",
            "卸载 Rust 工具链（rustc / cargo）",
            "语言",
            "Rust",
            utils::command_exists("cargo"),
            String::new(),
        ),
        option(
            FNM,
            "fnm",
            "卸载 fnm，并清理其数据目录与 shell 加载配置",
            "工具链",
            "Node",
            fnm_installed(),
            "会删除 ~/.fnm、~/.local/share/fnm 下已安装的 Node 版本。".to_string(),
        ),
        option(
            NVM,
            "nvm",
            "卸载 nvm（删除 ~/.nvm 与 shell 加载配置）",
            "工具链",
            "Node",
            nvm_installed(),
            "macOS 专属；会删除 ~/.nvm 下已安装的 Node 版本。".to_string(),
        ),
        option(
            NRM,
            "nrm",
            "卸载全局 nrm，并清理 npm registry 的 shell 配置块",
            "工具链",
            "Node",
            utils::command_exists("nrm"),
            String::new(),
        ),
        option(
            GO_G,
            "voidint/g",
            "卸载 g 版本工具，删除 ~/.g 与 shell 配置块",
            "工具链",
            "Go",
            crate::go::g_binary_path().is_some_and(|path| path.is_file()),
            "会删除 ~/.g 下由 g 管理的全部 Go 版本。".to_string(),
        ),
        option(
            GO_GVM,
            "gvm",
            "卸载 gvm 版本工具，删除 ~/.gvm 与 shell 配置块",
            "工具链",
            "Go",
            crate::go::gvm_script_path().is_some_and(|path| path.is_file()),
            "macOS / Linux 专属；会删除 ~/.gvm 下所有 Go 版本与 pkgset。".to_string(),
        ),
        option(
            SDKMAN,
            "SDKMAN!",
            "卸载 SDKMAN!，删除 ~/.sdkman 与 shell 配置块",
            "工具链",
            "Java",
            crate::java::sdkman_init_path().is_some_and(|path| path.is_file()),
            "macOS / Linux 专属（Windows 需 WSL）；会删除 ~/.sdkman 下所有 JDK、Maven、Gradle 版本。".to_string(),
        ),
        option(
            JABBA,
            "Jabba",
            "卸载 Jabba，删除 ~/.jabba 与 shell 配置块",
            "工具链",
            "Java",
            crate::java::jabba_binary_path().is_some_and(|path| path.is_file()),
            "会删除 ~/.jabba 下所有 JDK 版本；若 Java 由 Jabba 提供，卸载后 java 命令将不可用。".to_string(),
        ),
        option(
            UV,
            "uv",
            "卸载 uv，删除 ~/.local/bin/uv、~/.config/uv 与 shell 配置块",
            "工具链",
            "Python",
            crate::python::uv_binary_path().is_some_and(|path| path.is_file()),
            "会删除 ~/.config/uv/uv.toml 镜像配置与 uv 管理的 Python 版本；若 Python 由 uv 提供，卸载后 python 命令将不可用。".to_string(),
        ),
        option(
            PYENV,
            "pyenv",
            "卸载 pyenv，删除 ~/.pyenv 与 shell 配置块",
            "工具链",
            "Python",
            crate::python::pyenv_dir().is_some_and(|dir| dir.join("bin").join("pyenv").is_file()),
            "macOS / Linux 专属；会删除 ~/.pyenv 下所有 Python 版本。".to_string(),
        ),
        option(
            MAVEN,
            "Maven",
            "卸载 Maven 本体（~/.devkit/maven 或 brew 包），并移除 devkit 写入的 settings.xml 镜像块与 shell 配置块",
            "工具链",
            "Java",
            crate::maven::installed(),
            "只移除 settings.xml 中带 devkit 标记的镜像块，其余镜像与私有仓库凭据保持不变；~/.m2/repository 缓存不会删除。".to_string(),
        ),
        option(
            BREW,
            "Homebrew",
            "通过官方卸载脚本移除 Homebrew，并清理其镜像与 shellenv 配置",
            "包管理器",
            "",
            brew_installed(),
            format!(
                "会删除 {brew_prefix} 及其安装的所有包；卸载后本工具无法再用 brew 安装语言，请放在最后一项。"
            ),
        ),
    ];
    StatusInfo {
        options,
        excluded: vec![
            "Xcode（含 Command Line Tools）：与系统深度集成，卸载需管理员权限且会破坏 brew 前置依赖，不在卸载范围。"
                .to_string(),
        ],
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct VersionTarget {
    /// 版本工具 id，如 nvm / fnm / g / sdkman。
    pub manager: String,
    /// 已安装版本标识，来自 /api/uninstall/packages。
    pub version: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UninstallRequest {
    pub manager: String,
    #[serde(default = "default_java_version")]
    pub java_version: u32,
    #[serde(default)]
    pub targets: Vec<String>,
    /// 选择性卸载的 Homebrew 包，格式 `formula:xxx` / `cask:xxx`。
    #[serde(default)]
    pub brew_packages: Vec<String>,
    /// 选择性卸载的版本管理器内版本。
    #[serde(default)]
    pub versions: Vec<VersionTarget>,
    /// 已确认卸载「当前正在使用」的默认版本；未确认时后端直接拒绝，避免静默破坏环境。
    #[serde(default)]
    pub confirm_in_use: bool,
    #[serde(default)]
    pub dry_run: bool,
}

fn default_java_version() -> u32 {
    tools::DEFAULT_JAVA_VERSION
}

/// 版本工具 id → 展示名与所属语言。顺序与页面过滤保持一致。
fn version_manager_info(id: &str) -> Option<(&'static str, &'static str)> {
    match id {
        "fnm" => Some(("fnm", "Node")),
        "nvm" => Some(("nvm", "Node")),
        "g" => Some(("voidint/g", "Go")),
        "gvm" => Some(("gvm", "Go")),
        "sdkman" => Some(("SDKMAN!", "Java")),
        "jabba" => Some(("Jabba", "Java")),
        "uv" => Some(("uv", "Python")),
        "pyenv" => Some(("pyenv", "Python")),
        "rustup" => Some(("rustup", "Rust")),
        _ => None,
    }
}

/// 版本工具是否在当前平台可用。nvm/gvm/sdkman/pyenv 是 Unix shell 脚本，
/// Windows 原生不支持，它们的卸载命令也是 bash 语法，绝不能在 PowerShell 下执行。
fn version_manager_supported(id: &str) -> bool {
    if cfg!(target_os = "windows") {
        matches!(id, "fnm" | "g" | "jabba" | "uv" | "rustup")
    } else {
        true
    }
}

/// 只接受包管理器 / 版本工具会用到的安全标识，杜绝命令注入。
fn safe_token(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.+@".contains(&b))
}

/// `formula:git` / `cask:visual-studio-code` → 对应的卸载命令。
fn brew_package_command(id: &str) -> Option<String> {
    let (kind, name) = id.split_once(':')?;
    if !matches!(kind, "formula" | "cask") || !safe_token(name) {
        return None;
    }
    Some(format!("brew uninstall --{kind} {name}"))
}

/// 校验版本卸载项并生成对应命令；命令与预览共用同一套映射。
///
/// 注意：这里绝不使用 `g self uninstall`。该命令会打印
/// `Are you sure you want to uninstall g? (Y/n)` 并等待用户输入，在后台服务 / 桌面应用里会挂起。
/// 卸载 voidint/g 本体统一走 `rm -rf ~/.g`；卸载 Go 版本用无交互的 `g uninstall <version>`。
fn version_uninstall_command(target: &VersionTarget) -> Option<String> {
    let manager = target.manager.trim();
    let version = target.version.trim();
    if version_manager_info(manager).is_none()
        || !version_manager_supported(manager)
        || !safe_token(version)
    {
        return None;
    }
    let command = match manager {
        "fnm" => format!(
            "fnm uninstall {}",
            version.strip_prefix('v').unwrap_or(version)
        ),
        "nvm" => format!("source \"$HOME/.nvm/nvm.sh\" && nvm uninstall {version}"),
        "g" => format!("g uninstall {version}"),
        "gvm" => format!("source \"$HOME/.gvm/scripts/gvm\" && gvm uninstall go{version}"),
        "sdkman" => {
            format!("source \"$HOME/.sdkman/bin/sdkman-init.sh\" && sdk uninstall java {version}")
        }
        "jabba" => format!("jabba uninstall {version}"),
        "uv" => format!("uv python uninstall {version}"),
        "pyenv" => format!("pyenv uninstall -f {version}"),
        "rustup" => format!("rustup toolchain uninstall {version}"),
        _ => return None,
    };
    Some(command)
}

fn installed_versions_from_dir(
    dir: PathBuf,
    manager: &'static str,
    language: &'static str,
    normalize: impl Fn(&str) -> Option<String>,
) -> Vec<InstalledVersion> {
    let Some((manager_label, _)) = version_manager_info(manager) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            // 只认真实目录：jabba 的 default / sdkman 的 current 等符号链接不是可卸载版本。
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                continue;
            }
            let label = entry.file_name().to_string_lossy().to_string();
            if let Some(version) = normalize(&label) {
                items.push(InstalledVersion {
                    manager: manager.to_string(),
                    manager_label,
                    version,
                    label,
                    language,
                    size_bytes: 0,
                    path: entry.path().to_string_lossy().to_string(),
                    in_use: false,
                });
            }
        }
    }
    items.sort_by(|left, right| right.label.cmp(&left.label));
    items
}

fn home_path(relative: &str) -> Option<PathBuf> {
    utils::home_dir().ok().map(|home| home.join(relative))
}

/// 目录占用：Unix 下用 `du -sk`（比逐层 stat 快得多）；
/// Windows 无 `du`，改为递归累加文件大小。任何失败按 0 处理，不影响其余项。
fn dir_size(path: &Path) -> u64 {
    #[cfg(not(windows))]
    {
        if let Ok(output) = Command::new("du").arg("-sk").arg(path).output()
            && output.status.success()
        {
            return String::from_utf8_lossy(&output.stdout)
                .split_whitespace()
                .next()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(0)
                * 1024;
        }
    }
    dir_size_recursive(path)
}

/// 跨平台递归统计目录体积（Windows 兜底，也是 Unix 下 du 失败时的兜底）。
fn dir_size_recursive(path: &Path) -> u64 {
    let Ok(meta) = fs::metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    let mut total = 0u64;
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        total += dir_size_recursive(&entry.path());
    }
    total
}

/// 并行统计一批路径的体积，避免几十个目录串行卡住扫描。
fn sizes_parallel(paths: &[PathBuf]) -> Vec<u64> {
    let mut sizes = vec![0u64; paths.len()];
    std::thread::scope(|scope| {
        let handles: Vec<_> = paths
            .iter()
            .map(|path| scope.spawn(move || dir_size(path)))
            .collect();
        for (slot, handle) in sizes.iter_mut().zip(handles) {
            *slot = handle.join().unwrap_or(0);
        }
    });
    sizes
}

fn read_trimmed(path: PathBuf) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let value = text.trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn link_name(path: PathBuf) -> Option<String> {
    let target = fs::read_link(path).ok()?;
    Some(target.file_name()?.to_string_lossy().to_string())
}

/// 各版本管理器「当前默认版本」的标识，用于给正在使用的版本打高危标记。
fn current_version_label(manager: &str) -> Option<String> {
    let home = utils::home_dir().ok()?;
    match manager {
        "nvm" => {
            let mut alias = read_trimmed(home.join(".nvm/alias/default"))?;
            if alias == "node" {
                alias = read_trimmed(home.join(".nvm/alias/node"))?;
            } else if let Some(rest) = alias.strip_prefix("lts/") {
                let path = if rest == "*" {
                    home.join(".nvm/alias/lts/*")
                } else {
                    home.join(".nvm/alias/lts").join(rest)
                };
                alias = read_trimmed(path)?;
            }
            Some(alias)
        }
        "fnm" => {
            for base in [".local/share/fnm", ".fnm"] {
                let Ok(target) = fs::read_link(home.join(base).join("aliases/default")) else {
                    continue;
                };
                let text = target.to_string_lossy().to_string();
                if let Some(index) = text.find("node-versions/") {
                    let name = text[index + "node-versions/".len()..]
                        .split('/')
                        .next()
                        .unwrap_or("");
                    if !name.is_empty() {
                        return Some(name.to_string());
                    }
                }
            }
            None
        }
        "g" => link_name(home.join(".g/go")),
        "gvm" => {
            let text = fs::read_to_string(home.join(".gvm/environments/default")).ok()?;
            let key = "gvm_go_name=\"";
            let start = text.find(key)? + key.len();
            let rest = &text[start..];
            let name = &rest[..rest.find('"')?];
            Some(name.strip_prefix("go").unwrap_or(name).to_string())
        }
        "sdkman" => link_name(home.join(".sdkman/candidates/java/current")),
        "jabba" => link_name(home.join(".jabba/jdk/default"))
            .or_else(|| read_trimmed(home.join(".jabba/default.alias"))),
        "pyenv" => read_trimmed(home.join(".pyenv/version")),
        "rustup" => {
            let text = fs::read_to_string(home.join(".rustup/settings.toml")).ok()?;
            for line in text.lines() {
                if let Some(rest) = line.trim().strip_prefix("default_toolchain") {
                    let value = rest
                        .trim_start()
                        .strip_prefix('=')?
                        .trim()
                        .trim_matches('"');
                    return (!value.is_empty()).then(|| value.to_string());
                }
            }
            None
        }
        _ => None,
    }
}

/// 版本目录名是否就是当前默认版本；nvm 别名可能只写大版本（如 16），按前缀匹配。
fn version_matches(label: &str, current: &str) -> bool {
    let label = label.trim().trim_start_matches('v');
    let current = current.trim().trim_start_matches('v');
    if label == current {
        return true;
    }
    !current.contains('.') && label.starts_with(&format!("{current}."))
}

/// 版本管理器 id → 承载它的工具本体 id（用于体积去重）；rustup 无对应工具目录。
fn tool_of_manager(manager: &str) -> Option<&'static str> {
    match manager {
        "fnm" => Some(FNM),
        "nvm" => Some(NVM),
        "g" => Some(GO_G),
        "gvm" => Some(GO_GVM),
        "sdkman" => Some(SDKMAN),
        "jabba" => Some(JABBA),
        "uv" => Some(UV),
        "pyenv" => Some(PYENV),
        _ => None,
    }
}

/// 卸载工具本体时会删除的路径（语言本体由包管理器卸载，不在此列）。
fn tool_paths(id: &str) -> Vec<PathBuf> {
    let Ok(home) = utils::home_dir() else {
        return Vec::new();
    };
    match id {
        FNM => vec![
            home.join(".local/bin/fnm"),
            home.join(".fnm"),
            home.join(".local/share/fnm"),
        ],
        NVM => vec![home.join(".nvm")],
        GO_G => vec![home.join(".g")],
        GO_GVM => vec![home.join(".gvm")],
        SDKMAN => vec![home.join(".sdkman")],
        JABBA => vec![home.join(".jabba")],
        UV => vec![
            home.join(".local/bin/uv"),
            home.join(".local/bin/uvx"),
            home.join(".config/uv"),
            home.join(".local/share/uv"),
        ],
        PYENV => vec![home.join(".pyenv")],
        MAVEN => crate::maven::uninstall_paths(),
        BREW => vec![PathBuf::from(
            platform::mac_info()
                .map(|mac| mac.brew_prefix)
                .unwrap_or("/usr/local"),
        )],
        _ => Vec::new(),
    }
}

fn brew_dir(kind: &str) -> Option<PathBuf> {
    let flag = if kind == "cask" {
        "--caskroom"
    } else {
        "--cellar"
    };
    let output = Command::new(brew_program()).arg(flag).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// Homebrew 反向依赖与「是否作为依赖安装」，来自一次 `brew info --json=v2 --installed`。
#[derive(Default)]
struct BrewFacts {
    dependents: HashMap<String, Vec<String>>,
    as_dependency: HashSet<String>,
    /// 依赖信息是否成功读取；失败时页面要提示「依赖未知」，不能静默当成无依赖。
    available: bool,
}

fn brew_facts() -> BrewFacts {
    let mut facts = BrewFacts::default();
    let Ok(output) = Command::new(brew_program())
        .args(["info", "--json=v2", "--installed"])
        .output()
    else {
        return facts;
    };
    if !output.status.success() {
        return facts;
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return facts;
    };
    let Some(formulae) = value.get("formulae").and_then(|item| item.as_array()) else {
        return facts;
    };
    for formula in formulae {
        let Some(name) = formula.get("name").and_then(|item| item.as_str()) else {
            continue;
        };
        let mut on_request = false;
        let mut deps: Vec<String> = Vec::new();
        if let Some(entries) = formula.get("installed").and_then(|item| item.as_array()) {
            for entry in entries {
                if entry
                    .get("installed_on_request")
                    .and_then(|item| item.as_bool())
                    .unwrap_or(true)
                {
                    on_request = true;
                }
                if let Some(list) = entry
                    .get("runtime_dependencies")
                    .and_then(|item| item.as_array())
                {
                    for dep in list {
                        let dep_name = dep
                            .get("full_name")
                            .or_else(|| dep.get("name"))
                            .and_then(|item| item.as_str())
                            .unwrap_or("");
                        if !dep_name.is_empty() {
                            deps.push(dep_name.to_string());
                        }
                    }
                }
            }
        }
        if let Some(list) = formula
            .get("runtime_dependencies")
            .and_then(|item| item.as_array())
        {
            for dep in list {
                if let Some(dep_name) = dep.as_str() {
                    deps.push(dep_name.to_string());
                }
            }
        }
        deps.sort();
        deps.dedup();
        for dep in deps {
            let slot = facts.dependents.entry(dep).or_default();
            if !slot.iter().any(|item| item == name) {
                slot.push(name.to_string());
            }
        }
        if !on_request {
            facts.as_dependency.insert(name.to_string());
        }
    }
    for list in facts.dependents.values_mut() {
        list.sort();
    }
    facts.available = true;
    facts
}

/// 扫描卸载清单：工具本体、Homebrew 包、各版本管理器已装版本，含体积、路径与风险标记。
pub fn package_status() -> PackageStatus {
    let facts = brew_facts();
    let cellar = brew_dir("formula");
    let caskroom = brew_dir("cask");
    let mut warnings: Vec<String> = Vec::new();

    let mut brew_packages = Vec::new();
    if brew_installed() {
        for (kind, args) in [
            ("formula", vec!["list", "--formula"]),
            ("cask", vec!["list", "--cask"]),
        ] {
            let output = Command::new(brew_program()).args(args).output();
            let Ok(output) = output else {
                warnings.push(format!(
                    "无法执行 brew 读取 {kind} 列表，包清单可能不完整（请确认 brew 可用）。"
                ));
                continue;
            };
            if !output.status.success() {
                warnings.push(format!(
                    "brew list --{kind} 执行失败，包清单可能不完整：{}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
                continue;
            }
            let base = if kind == "cask" { &caskroom } else { &cellar };
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                let name = line.trim();
                if safe_token(name) {
                    brew_packages.push(BrewPackage {
                        id: format!("{kind}:{name}"),
                        name: name.to_string(),
                        kind,
                        size_bytes: 0,
                        path: base
                            .as_ref()
                            .map(|dir| dir.join(name).to_string_lossy().to_string())
                            .unwrap_or_default(),
                        dependents: facts.dependents.get(name).cloned().unwrap_or_default(),
                        installed_as_dependency: facts.as_dependency.contains(name),
                    });
                }
            }
        }
        if !facts.available {
            warnings.push(
                "未能读取 Homebrew 依赖关系（brew info 失败），「被依赖」标记可能缺失，卸载前请自行确认。"
                    .to_string(),
            );
        }
    }
    brew_packages.sort_by(|left, right| left.name.cmp(&right.name));

    let mut versions = Vec::new();
    for dir in [
        home_path(".local/share/fnm/node-versions"),
        home_path(".fnm/node-versions"),
    ]
    .into_iter()
    .flatten()
    {
        versions.extend(installed_versions_from_dir(dir, "fnm", "Node", |label| {
            label
                .strip_prefix('v')
                .filter(|value| safe_token(value))
                .map(str::to_string)
        }));
    }
    if let Some(dir) = home_path(".nvm/versions/node") {
        versions.extend(installed_versions_from_dir(dir, "nvm", "Node", |label| {
            safe_token(label).then(|| label.to_string())
        }));
    }
    if let Some(dir) = home_path(".g/versions") {
        versions.extend(installed_versions_from_dir(dir, "g", "Go", |label| {
            safe_token(label).then(|| label.to_string())
        }));
    }
    if let Some(dir) = home_path(".gvm/gos") {
        versions.extend(installed_versions_from_dir(dir, "gvm", "Go", |label| {
            label
                .strip_prefix("go")
                .filter(|value| safe_token(value))
                .map(str::to_string)
        }));
    }
    if let Some(dir) = home_path(".sdkman/candidates/java") {
        versions.extend(installed_versions_from_dir(
            dir,
            "sdkman",
            "Java",
            |label| safe_token(label).then(|| label.to_string()),
        ));
    }
    if let Some(dir) = home_path(".jabba/jdk") {
        versions.extend(installed_versions_from_dir(dir, "jabba", "Java", |label| {
            if label.contains('@') && safe_token(label) {
                Some(label.to_string())
            } else {
                None
            }
        }));
    }
    if let Some(dir) = home_path(".pyenv/versions") {
        versions.extend(installed_versions_from_dir(
            dir,
            "pyenv",
            "Python",
            |label| safe_token(label).then(|| label.to_string()),
        ));
    }
    if let Some(dir) = home_path(".local/share/uv/python") {
        versions.extend(installed_versions_from_dir(dir, "uv", "Python", |label| {
            label
                .strip_prefix("cpython-")
                .and_then(|rest| rest.split('-').next())
                .filter(|value| value.bytes().any(|b| b.is_ascii_digit()) && safe_token(value))
                .map(str::to_string)
        }));
    }
    if let Some(dir) = home_path(".rustup/toolchains") {
        versions.extend(installed_versions_from_dir(
            dir,
            "rustup",
            "Rust",
            |label| (label.contains('-') && safe_token(label)).then(|| label.to_string()),
        ));
    }

    // 体积与「当前使用中」标记：目录并行统计，避免扫描卡顿。
    let brew_paths: Vec<PathBuf> = brew_packages
        .iter()
        .map(|item| PathBuf::from(&item.path))
        .collect();
    for (item, size) in brew_packages.iter_mut().zip(sizes_parallel(&brew_paths)) {
        item.size_bytes = size;
    }
    let version_paths: Vec<PathBuf> = versions
        .iter()
        .map(|item| PathBuf::from(&item.path))
        .collect();
    for (item, size) in versions.iter_mut().zip(sizes_parallel(&version_paths)) {
        item.size_bytes = size;
    }
    for item in versions.iter_mut() {
        if let Some(current) = current_version_label(&item.manager) {
            // gvm 的目录名是 go1.20、卸载标识是 1.20，两者都要比对，避免漏判默认版本。
            item.in_use =
                version_matches(&item.label, &current) || version_matches(&item.version, &current);
        }
    }

    // 工具本体：复用卸载页选项，补充将被删除的路径与体积；只保留已安装的。
    let mut tools: Vec<ToolItem> = status_info()
        .options
        .into_iter()
        .filter(|option| option.installed)
        .map(|option| {
            let existing: Vec<PathBuf> = tool_paths(option.id)
                .into_iter()
                .filter(|path| path.exists())
                .collect();
            let size_bytes = sizes_parallel(&existing).into_iter().sum();
            ToolItem {
                id: option.id,
                label: option.label,
                description: option.description,
                category: option.category,
                language: option.language,
                installed: option.installed,
                warning: option.warning,
                size_bytes,
                paths: existing
                    .iter()
                    .map(|path| path.to_string_lossy().to_string())
                    .collect(),
            }
        })
        .collect();
    tools.sort_by(|left, right| left.category.cmp(right.category));

    // 总占用去重：版本目录若已被工具本体目录覆盖，不重复计入；Homebrew 本体已含其包目录。
    let installed_tools: HashSet<&str> = tools.iter().map(|tool| tool.id).collect();
    let mut total_bytes: u64 = tools.iter().map(|tool| tool.size_bytes).sum();
    if !installed_tools.contains(BREW) {
        total_bytes += brew_packages
            .iter()
            .map(|item| item.size_bytes)
            .sum::<u64>();
    }
    for item in &versions {
        let covered = tool_of_manager(&item.manager).is_some_and(|id| installed_tools.contains(id));
        if !covered {
            total_bytes += item.size_bytes;
        }
    }

    PackageStatus {
        brew_packages,
        versions,
        tools,
        total_bytes,
        scanned_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_secs())
            .unwrap_or(0),
        warnings,
        preflight: environment_status(),
    }
}

/// 校验结果：目标、Homebrew 包与版本工具内的版本分开保存，执行时按安全顺序处理。
pub struct ValidatedUninstall {
    pub manager: PackageManager,
    pub targets: Vec<String>,
    pub brew_packages: Vec<String>,
    pub versions: Vec<VersionTarget>,
}

/// 执行顺序：先工具链、再语言、最后包管理器，避免先删 brew 导致后续命令不可用。
const ORDER: [&str; 16] = [
    NRM, FNM, NVM, GO_G, GO_GVM, SDKMAN, JABBA, UV, PYENV, MAVEN, GO, JAVA, NODE, PYTHON, RUST,
    BREW,
];

fn known_target(id: &str) -> bool {
    ORDER.contains(&id.trim())
}

/// 在用户真实登录 shell 中运行命令。版本管理器命令可能是 shell 函数（nvm/sdk/jabba/gvm），
/// 必须通过登录 shell + 补齐后的 PATH 才能解析到；直接 `bash -c` 会 command not found。
fn run_in_host_shell(shell: &ShellInfo, command: &str) -> Result<()> {
    #[cfg(windows)]
    let args = vec!["-NoProfile", "-Command", command];
    #[cfg(not(windows))]
    let args = vec!["-lc", command];
    utils::run_command_env(&shell.program, &args, &[("PATH", &shell.path)])
}

/// 版本管理器不可用时，直接删除已知版本目录（只删扫描时列出的精确目录）。
/// 优先删除版本目录本身；uv 的目录带平台后缀，按前缀精确匹配。
fn remove_version_dir(target: &VersionTarget) -> Result<bool> {
    let Ok(home) = utils::home_dir() else {
        return Ok(false);
    };
    let version = target.version.trim();
    let mut candidates: Vec<PathBuf> = match target.manager.as_str() {
        "fnm" => vec![
            home.join(format!(".fnm/node-versions/v{version}")),
            home.join(format!(".local/share/fnm/node-versions/v{version}")),
        ],
        "nvm" => vec![home.join(format!(".nvm/versions/node/v{version}"))],
        "g" => vec![home.join(format!(".g/versions/{version}"))],
        "gvm" => vec![
            home.join(format!(".gvm/gos/go{version}")),
            home.join(format!(".gvm/gos/{version}")),
        ],
        "sdkman" => vec![home.join(format!(".sdkman/candidates/java/{version}"))],
        "jabba" => vec![home.join(format!(".jabba/jdk/{version}"))],
        "pyenv" => vec![home.join(format!(".pyenv/versions/{version}"))],
        "rustup" => vec![home.join(format!(".rustup/toolchains/{version}"))],
        "uv" => {
            let root = home.join(".local/share/uv/python");
            let prefix = format!("cpython-{version}-");
            let mut matched = Vec::new();
            if let Ok(entries) = fs::read_dir(&root) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with(&prefix) && entry.path().is_dir() {
                        matched.push(entry.path());
                    }
                }
            }
            matched
        }
        _ => Vec::new(),
    };
    candidates.retain(|path| path.exists());
    if candidates.is_empty() {
        return Ok(false);
    }
    for path in &candidates {
        utils::step(&format!("兜底删除版本目录：{}", path.display()));
        remove_path(path, true)?;
    }
    Ok(true)
}

/// 校验请求并解析为包管理器、目标、Homebrew 包与版本卸载项。
pub fn validate(request: &UninstallRequest) -> Result<ValidatedUninstall> {
    // 前端可能残留语言专属管理器（uv/sdkman/g/fnm 等），它们不是系统包管理器。
    // 卸载语言本体/工具链时统一兜底到当前平台的系统包管理器，避免预览被 400 拒绝、按钮置灰。
    let fallback = if cfg!(target_os = "windows") {
        PackageManager::Winget
    } else {
        PackageManager::Brew
    };
    let manager = PackageManager::parse_id(&request.manager).unwrap_or(fallback);
    let valid = (manager.is_macos() && cfg!(target_os = "macos"))
        || (manager.is_windows() && cfg!(target_os = "windows"));
    if !valid {
        bail!("包管理器 {} 不适用于当前系统", manager.label());
    }
    let mut selected = Vec::new();
    for id in &request.targets {
        let id = id.trim();
        if !known_target(id) {
            bail!("不支持卸载的目标或已被排除：{id}（Xcode / CLT 不可卸载）");
        }
        if !selected.contains(&id.to_string()) {
            selected.push(id.to_string());
        }
    }

    let mut brew_packages = Vec::new();
    for id in &request.brew_packages {
        let id = id.trim();
        if brew_package_command(id).is_none() {
            bail!("非法的 Homebrew 包标识：{id}");
        }
        if !brew_packages.contains(&id.to_string()) {
            brew_packages.push(id.to_string());
        }
    }

    let mut versions = Vec::new();
    for item in &request.versions {
        let target = VersionTarget {
            manager: item.manager.trim().to_string(),
            version: item.version.trim().to_string(),
        };
        if version_uninstall_command(&target).is_none() {
            bail!("非法的版本卸载项：{} / {}", target.manager, target.version);
        }
        if !versions.contains(&target) {
            versions.push(target);
        }
    }

    if selected.is_empty() && brew_packages.is_empty() && versions.is_empty() {
        bail!("请至少选择一个要卸载的目标、包或版本");
    }

    // 安全网：正在使用的默认版本必须显式确认，否则拒绝预览与执行。
    let in_use: Vec<String> = versions
        .iter()
        .filter(|item| {
            current_version_label(&item.manager)
                .is_some_and(|current| version_matches(&item.version, &current))
        })
        .map(|item| {
            let label = version_manager_info(&item.manager)
                .map(|info| info.0)
                .unwrap_or(item.manager.as_str());
            format!("{label} {}", item.version)
        })
        .collect();
    if !in_use.is_empty() && !request.confirm_in_use {
        bail!(
            "以下版本当前正在使用（默认版本），卸载后相关命令会立即失效：{}。确认无误请勾选「我已确认删除使用中的版本」后重试。",
            in_use.join("、")
        );
    }
    // java_version 仅用于包名映射，且 package_name() 对非 17/25 已兜底为 temurin@21，
    // 因此不再因版本值拒绝整个卸载预览（旧逻辑会让 Java 8~27 的卸载按钮置灰）。
    // 统一按执行顺序返回：工具链 → 语言 → 包管理器。
    let targets = ORDER
        .iter()
        .filter(|id| selected.iter().any(|t| t == **id))
        .map(|id| id.to_string())
        .collect();
    Ok(ValidatedUninstall {
        manager,
        targets,
        brew_packages,
        versions,
    })
}

#[derive(Serialize)]
pub struct UninstallPlan {
    pub description: String,
    pub features: Vec<String>,
    pub commands: Vec<String>,
    pub warnings: Vec<String>,
    /// 预检结果：终端信息、命令可达性与兜底方式。
    pub preflight: PreflightInfo,
}

/// 生成卸载预览，命令与实际执行共用同一套映射。
pub fn plan(request: &UninstallRequest) -> Result<UninstallPlan> {
    let validated = validate(request)?;
    let manager = validated.manager;
    let targets = validated.targets.clone();
    let preflight = preflight(&validated);
    let mut commands = Vec::new();
    let mut warnings = Vec::new();

    // 把终端与命令可达性放在命令列表最前面，让用户先看环境再决定是否执行。
    commands.push(format!(
        "# 环境预检：终端 {}（{}），配置 {}；命令在登录 shell 中执行并补齐用户工具目录",
        preflight.shell.name, preflight.shell.program, preflight.shell.profile
    ));
    for check in &preflight.commands {
        if check.available {
            commands.push(format!(
                "# 环境预检：{} 可用（{}）",
                check.label, check.detail
            ));
        } else {
            commands.push(format!(
                "# 环境预检：{} 不可调用（{}），兜底 {}",
                check.label, check.detail, check.fallback
            ));
        }
    }
    warnings.extend(preflight.warnings.clone());

    // 先删具体版本，再删版本工具本体，否则工具移除后版本卸载命令无法执行。
    if !validated.versions.is_empty() {
        commands.push("# 卸载版本管理器中已安装的指定版本（保留版本工具本体）".to_string());
        for target in &validated.versions {
            if let Some(command) = version_uninstall_command(target) {
                commands.push(command);
            }
        }
    }

    if targets.contains(&NRM.to_string()) {
        commands.push("# 卸载全局 nrm".to_string());
        commands.push("npm uninstall -g nrm".to_string());
    }
    if targets.contains(&FNM.to_string()) {
        commands.push("# 卸载 fnm（二进制/brew 安装均可）".to_string());
        commands.push("brew uninstall fnm  # 若通过 brew 安装".to_string());
        commands.push("rm -f ~/.local/bin/fnm".to_string());
        commands.push("rm -rf ~/.fnm ~/.local/share/fnm".to_string());
    }
    if targets.contains(&NVM.to_string()) {
        commands.push("# 卸载 nvm".to_string());
        commands.push("rm -rf ~/.nvm".to_string());
    }
    if targets.contains(&GO_G.to_string()) {
        commands.push("# 卸载 voidint/g".to_string());
        commands.push("rm -rf ~/.g  # 含 g 本体与全部已装 Go 版本".to_string());
    }
    if targets.contains(&GO_GVM.to_string()) {
        commands.push("# 卸载 gvm".to_string());
        commands.push("rm -rf ~/.gvm  # 含 gvm 本体、Go 版本与 pkgset".to_string());
    }
    if targets.contains(&SDKMAN.to_string()) {
        commands.push("# 卸载 SDKMAN!".to_string());
        commands.push("rm -rf ~/.sdkman  # 含 SDKMAN 本体与全部 JDK/Maven/Gradle 版本".to_string());
    }
    if targets.contains(&JABBA.to_string()) {
        commands.push("# 卸载 Jabba".to_string());
        commands.push("rm -rf ~/.jabba  # 含 Jabba 本体与全部 JDK 版本".to_string());
    }
    if targets.contains(&UV.to_string()) {
        commands.push("# 卸载 uv".to_string());
        commands.push("rm -f ~/.local/bin/uv ~/.local/bin/uvx".to_string());
        commands.push("rm -rf ~/.config/uv  # 含 devkit 写入的国内镜像配置".to_string());
    }
    if targets.contains(&PYENV.to_string()) {
        commands.push("# 卸载 pyenv".to_string());
        commands.push("rm -rf ~/.pyenv  # 含 pyenv 本体与全部 Python 版本".to_string());
    }
    if targets.contains(&MAVEN.to_string()) {
        commands.push("# 卸载 Maven".to_string());
        commands.push("rm -rf ~/.devkit/maven  # 二进制方式安装的 Maven 本体".to_string());
        commands.push("brew uninstall maven  # 若通过 Homebrew 安装（未安装则跳过）".to_string());
        commands.push(
            "# 从 ~/.m2/settings.xml 移除 devkit 写入的镜像块，其余镜像与凭据保持不变".to_string(),
        );
    }
    for tool in [Tool::Go, Tool::Java, Tool::Node, Tool::Python, Tool::Rust] {
        if targets.contains(&tool.short_name().to_string()) {
            commands.push(format!(
                "# 卸载 {}{}",
                tool.display_name(),
                if manager == PackageManager::Brew && tool == Tool::Java {
                    "（--cask）"
                } else {
                    ""
                }
            ));
            commands.push(manager.uninstall_command(tool, request.java_version));
        }
    }
    if !validated.brew_packages.is_empty() {
        commands.push("# 选择性卸载 Homebrew 已安装包（保留 Homebrew 本体）".to_string());
        for id in &validated.brew_packages {
            if let Some(command) = brew_package_command(id) {
                commands.push(command);
            }
        }
    }
    if targets.contains(&BREW.to_string()) {
        commands.push("# 卸载 Homebrew（官方脚本，原始地址 + 国内代理依次尝试）".to_string());
        commands.push(
            "/bin/bash -c \"$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/uninstall.sh)\""
                .to_string(),
        );
    }

    let shell_targets = targets
        .iter()
        .filter(|id| {
            [
                FNM, NVM, NRM, GO_G, GO_GVM, SDKMAN, JABBA, UV, PYENV, MAVEN, BREW,
            ]
            .contains(&id.as_str())
        })
        .count();
    if shell_targets > 0 {
        commands.push("# 清理 devkit 写入的 shell 配置块（幂等，仅删除自己的标记块）".to_string());
    }

    warnings.push("卸载操作不可逆，请确认已备份需要的环境配置。".to_string());
    warnings.push("Xcode 与 Command Line Tools 不在卸载范围内。".to_string());
    if targets.contains(&BREW.to_string()) && targets.len() > 1 {
        warnings.push(
            "已选择同时卸载 Homebrew 与其它项：实际执行会先卸载其它项，最后卸载 Homebrew。"
                .to_string(),
        );
    }
    if !validated.brew_packages.is_empty() || !validated.versions.is_empty() {
        warnings.push(
            "选择性卸载包或版本时会保留对应的包管理器 / 版本工具本体；如同时勾选了卸载工具本体，将先删具体包与版本，再删工具本体。"
                .to_string(),
        );
    }
    if request.dry_run {
        warnings.push("预览模式：只打印命令与将删除的路径，不会真实删除任何文件。".to_string());
    }

    let mut labels: Vec<String> = targets.clone();
    labels.extend(validated.brew_packages.iter().map(|id| {
        id.split_once(':')
            .map(|(_, name)| name.to_string())
            .unwrap_or_else(|| id.clone())
    }));
    labels.extend(
        validated
            .versions
            .iter()
            .map(|item| format!("{} {}", item.manager, item.version)),
    );
    Ok(UninstallPlan {
        description: format!(
            "按你的选择卸载 {} 项（{}），Xcode 不受影响。",
            labels.len(),
            labels.join("、")
        ),
        features: vec![
            "只卸载你主动勾选的目标、包或版本，默认不预选任何项".to_string(),
            "可逐项卸载 Homebrew 已安装包，以及 fnm/nvm/g/gvm/SDKMAN/Jabba/uv/pyenv/rustup 中的单个版本".to_string(),
            "卸载语言时使用与安装时相同的包名映射，避免残留".to_string(),
            "自动清理 devkit 写入 shell 配置的加载块，避免留下失效命令".to_string(),
            "执行顺序固定为：具体版本 → 工具链 → 语言 → Homebrew 包 → 包管理器本体".to_string(),
        ],
        commands,
        warnings,
        preflight,
    })
}

/// 从 shell 配置中移除指定标记块（仅删除 devkit 自己的块，不触碰其它内容）。
fn strip_block(existing: &str, start: &str, end: &str) -> String {
    let mut result = existing.to_string();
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
    result
}

fn shell_profiles() -> Vec<PathBuf> {
    let Ok(home) = utils::home_dir() else {
        return Vec::new();
    };
    #[cfg(windows)]
    {
        vec![
            home.join("Documents")
                .join("PowerShell")
                .join("Microsoft.PowerShell_profile.ps1"),
        ]
    }
    #[cfg(not(windows))]
    {
        vec![home.join(".zshrc"), home.join(".bashrc")]
    }
}

/// 清理 devkit 写入的 shell 配置块。fnm/nvm/nrm 一起清理，避免留下指向已删除工具的加载行。
fn clean_shell_blocks(targets: &[String]) -> Result<()> {
    let mut blocks = Vec::new();
    if targets
        .iter()
        .any(|id| [FNM, NVM, NRM].contains(&id.as_str()))
    {
        blocks.extend_from_slice(&SHELL_BLOCKS[0..3]);
    }
    if targets.contains(&BREW.to_string()) {
        blocks.extend_from_slice(&SHELL_BLOCKS[3..5]);
    }
    if targets
        .iter()
        .any(|id| [GO_G, GO_GVM].contains(&id.as_str()))
    {
        if targets.contains(&GO_G.to_string()) {
            blocks.push(SHELL_BLOCKS[5]);
        }
        if targets.contains(&GO_GVM.to_string()) {
            blocks.push(SHELL_BLOCKS[6]);
        }
        // direct 场景只写 GOPROXY，随 Go 语言卸载一起清理。
        if targets.contains(&GO.to_string()) {
            blocks.push(SHELL_BLOCKS[7]);
        }
    }
    if targets.contains(&SDKMAN.to_string()) {
        blocks.push(SHELL_BLOCKS[8]);
    }
    if targets.contains(&JABBA.to_string()) {
        blocks.push(SHELL_BLOCKS[9]);
    }
    // direct 场景只写 JAVA_HOME 说明块，随 Java 语言卸载一起清理。
    if targets.contains(&JAVA.to_string()) {
        blocks.push(SHELL_BLOCKS[10]);
    }
    if targets.contains(&UV.to_string()) {
        blocks.push(SHELL_BLOCKS[11]);
    }
    if targets.contains(&PYENV.to_string()) {
        blocks.push(SHELL_BLOCKS[12]);
    }
    // direct 场景的 Python 说明块，随 Python 语言卸载一起清理。
    if targets.contains(&PYTHON.to_string()) {
        blocks.push(SHELL_BLOCKS[13]);
    }
    if targets.contains(&MAVEN.to_string()) {
        blocks.push(SHELL_BLOCKS[14]);
    }
    if blocks.is_empty() {
        return Ok(());
    }

    for profile in shell_profiles() {
        if !profile.is_file() {
            continue;
        }
        let existing = fs::read_to_string(&profile)
            .with_context(|| format!("无法读取 {}", profile.display()))?;
        let mut updated = existing.clone();
        for (start, end) in &blocks {
            updated = strip_block(&updated, start, end);
        }
        if updated != existing {
            if is_dry_run() {
                utils::info(&format!(
                    "[dry-run] 将清理 {} 中 devkit 的 shell 配置块",
                    profile.display()
                ));
            } else {
                fs::write(&profile, format!("{updated}\n"))
                    .with_context(|| format!("无法写入 {}", profile.display()))?;
                utils::info(&format!("已清理 {} 中的 devkit 配置块", profile.display()));
            }
        }
    }
    Ok(())
}

fn remove_path(path: &Path, is_dir: bool) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    if is_dry_run() {
        utils::info(&format!(
            "[dry-run] 将删除 {}：{}",
            if is_dir { "目录" } else { "文件" },
            path.display()
        ));
        return Ok(());
    }
    if is_dir {
        fs::remove_dir_all(path).with_context(|| format!("无法删除目录 {}", path.display()))?;
    } else {
        fs::remove_file(path).with_context(|| format!("无法删除文件 {}", path.display()))?;
    }
    utils::info(&format!(
        "已删除 {}：{}",
        if is_dir { "目录" } else { "文件" },
        path.display()
    ));
    Ok(())
}

fn uninstall_fnm_soft() -> Result<()> {
    // brew 安装的 fnm 用 brew 卸载；二进制安装的直接删文件。两者都以 soft 方式执行，
    // 避免某一种安装方式不存在时中断整个卸载流程。
    if utils::command_exists("brew") && brew_installed() {
        utils::run_command_soft("brew", &["uninstall", "fnm"]);
    }
    if let Some(path) = fnm_binary_path() {
        remove_path(&path, false)?;
    }
    if let Ok(home) = utils::home_dir() {
        remove_path(&home.join(".fnm"), true)?;
        remove_path(&home.join(".local/share/fnm"), true)?;
    }
    Ok(())
}

fn uninstall_brew(manager: PackageManager) -> Result<()> {
    utils::step("卸载 Homebrew（官方卸载脚本）");
    if cfg!(not(target_os = "macos")) {
        bail!("Homebrew 仅存在于 macOS，当前系统无需卸载");
    }
    let script = utils::temp_path("homebrew-uninstall.sh");
    let urls = vec![
        "https://raw.githubusercontent.com/Homebrew/install/HEAD/uninstall.sh".to_string(),
        "https://ghfast.top/https://raw.githubusercontent.com/Homebrew/install/HEAD/uninstall.sh"
            .to_string(),
        "https://gh-proxy.com/https://raw.githubusercontent.com/Homebrew/install/HEAD/uninstall.sh"
            .to_string(),
        "https://ghproxy.net/https://raw.githubusercontent.com/Homebrew/install/HEAD/uninstall.sh"
            .to_string(),
    ];
    let used = utils::download_file_with_fallback(&urls, &script)?;
    utils::info(&format!("卸载脚本下载通道：{used}"));
    let script_path = script.to_string_lossy().to_string();
    utils::run_command_env(
        "/bin/bash",
        &[script_path.as_str()],
        &[("NONINTERACTIVE", "1")],
    )?;
    let _ = manager;
    Ok(())
}

fn uninstall_brew_packages(shell: &ShellInfo, packages: &[String]) -> Result<()> {
    let brew = brew_program().to_string_lossy().into_owned();
    for id in packages {
        let command = brew_package_command(id).expect("validate 已校验包标识");
        let name = id.split_once(':').map(|(_, name)| name).unwrap_or(id);
        utils::step(&format!("卸载 Homebrew 包：{name}"));
        // brew 用绝对路径，避免服务简 PATH 下 brew 不可见；再放进登录 shell 执行一次以兼容别名。
        let args: Vec<&str> = command
            .strip_prefix("brew ")
            .unwrap_or(&command)
            .split(' ')
            .collect();
        let direct = utils::run_command_soft(&brew, &args);
        if !direct && !utils::run_command_soft(&shell.program, &["-lic", &command]) {
            utils::warn(&format!("卸载 {name} 失败，可能已不存在；继续处理其余项"));
        }
    }
    Ok(())
}

/// 按用户选择执行卸载；顺序固定为具体版本 → 工具链 → 语言 → Homebrew 包 → 包管理器。
pub fn uninstall(request: &UninstallRequest) -> Result<()> {
    let validated = validate(request)?;
    let manager = validated.manager;
    let targets = validated.targets.clone();
    let preflight = preflight(&validated);
    tools::set_java_version(request.java_version);

    let mut selected_labels: Vec<String> = targets.clone();
    selected_labels.extend(validated.brew_packages.iter().map(|id| {
        id.split_once(':')
            .map(|(_, name)| name.to_string())
            .unwrap_or_else(|| id.clone())
    }));
    selected_labels.extend(
        validated
            .versions
            .iter()
            .map(|item| format!("{} {}", item.manager, item.version)),
    );
    utils::step(&format!(
        "开始卸载：{}（平台 {} / 包管理器 {}）",
        selected_labels.join("、"),
        platform::current_os(),
        manager.label()
    ));
    utils::info(&format!(
        "环境预检：终端 {}（{}），配置 {}，已补齐用户工具目录到 PATH",
        preflight.shell.name, preflight.shell.program, preflight.shell.profile
    ));
    for check in &preflight.commands {
        if !check.available {
            utils::warn(&format!(
                "{} 在当前终端不可调用（{}），将使用兜底：{}",
                check.label, check.detail, check.fallback
            ));
        }
    }
    if request.dry_run {
        utils::warn("预览模式：不会真实删除任何文件或包");
    }

    // 先卸载具体版本，保留版本工具本体（除非用户另外勾选了工具本体）。
    // 命令在用户真实登录 shell 中执行；命令不可用 / 执行失败时回退到直接删除已知目录，
    // 避免第一个 command not found 就中断整个任务。
    for target in &validated.versions {
        let command = version_uninstall_command(target).expect("validate 已校验版本项");
        utils::step(&format!("卸载 {}/{}", target.manager, target.version));
        let command_name = version_command_info(&target.manager, &target.version)
            .map(|info| info.0)
            .unwrap_or("");
        let reachable = preflight
            .commands
            .iter()
            .find(|check| check.name == command_name)
            .map(|check| check.available)
            .unwrap_or(true);
        let outcome = if reachable {
            run_in_host_shell(&preflight.shell, &command)
        } else {
            Err(anyhow::anyhow!("命令不可达"))
        };
        if let Err(error) = outcome {
            utils::warn(&format!("{command} 执行未成功：{error:#}"));
            if !remove_version_dir(target)? {
                utils::warn(&format!(
                    "未找到 {} {} 对应的版本目录，请手动清理；继续处理其余项",
                    target.manager, target.version
                ));
            }
        }
    }
    uninstall_brew_packages(&preflight.shell, &validated.brew_packages)?;

    let ordered: Vec<&str> = ORDER
        .iter()
        .copied()
        .filter(|id| targets.iter().any(|t| t == id))
        .collect();

    for id in ordered {
        match id {
            NRM => {
                utils::step("卸载 nrm");
                if utils::command_exists("npm") {
                    utils::run_command_soft("npm", &["uninstall", "-g", "nrm"]);
                } else {
                    utils::warn("未找到 npm，跳过 nrm 包卸载，仍会清理其 shell 配置块");
                }
            }
            FNM => {
                utils::step("卸载 fnm");
                uninstall_fnm_soft()?;
            }
            NVM => {
                utils::step("卸载 nvm");
                if let Some(dir) = nvm_dir() {
                    remove_path(&dir, true)?;
                }
            }
            GO_G => {
                utils::step("卸载 voidint/g");
                // 绝不调用 `g self uninstall`：它会打印 `(Y/n)` 并等待 stdin，
                // 在后台服务 / 桌面应用里会挂起。直接删除已知目录即可。
                if let Ok(home) = utils::home_dir() {
                    remove_path(&home.join(".g"), true)?;
                }
            }
            GO_GVM => {
                utils::step("卸载 gvm");
                if let Ok(home) = utils::home_dir() {
                    remove_path(&home.join(".gvm"), true)?;
                }
            }
            SDKMAN => {
                utils::step("卸载 SDKMAN!");
                if let Ok(home) = utils::home_dir() {
                    remove_path(&home.join(".sdkman"), true)?;
                }
            }
            JABBA => {
                utils::step("卸载 Jabba");
                if let Ok(home) = utils::home_dir() {
                    remove_path(&home.join(".jabba"), true)?;
                }
            }
            UV => {
                utils::step("卸载 uv");
                if let Ok(home) = utils::home_dir() {
                    remove_path(&home.join(".local/bin/uv"), false)?;
                    remove_path(&home.join(".local/bin/uvx"), false)?;
                    remove_path(&home.join(".config/uv"), true)?;
                }
            }
            PYENV => {
                utils::step("卸载 pyenv");
                if let Ok(home) = utils::home_dir() {
                    remove_path(&home.join(".pyenv"), true)?;
                }
            }
            MAVEN => {
                utils::step("卸载 Maven");
                // 二进制方式：直接删 ~/.devkit/maven；brew 方式：soft 卸载，未安装也不中断流程。
                if brew_installed() {
                    utils::run_command_soft("brew", &["uninstall", "maven"]);
                }
                if let Ok(base) = crate::maven::maven_home() {
                    remove_path(&base, true)?;
                }
                // 只移除 devkit 自己的镜像块，用户其它镜像与私有仓库凭据保持不变。
                crate::maven::remove_settings_block()?;
            }
            GO | JAVA | NODE | PYTHON | RUST => {
                let tool = match id {
                    GO => Tool::Go,
                    JAVA => Tool::Java,
                    NODE => Tool::Node,
                    PYTHON => Tool::Python,
                    RUST => Tool::Rust,
                    _ => unreachable!(),
                };
                utils::step(&format!(
                    "卸载 {}（{}: {}）",
                    tool.display_name(),
                    manager.label(),
                    manager.package_name(tool, request.java_version)
                ));
                if manager == PackageManager::Brew && !brew_installed() {
                    utils::warn("Homebrew 不可用，跳过该语言的 brew 卸载命令");
                    continue;
                }
                match manager {
                    PackageManager::Brew if tool == Tool::Java => {
                        let cask = manager.package_name(tool, request.java_version);
                        let brew = brew_program().to_string_lossy().into_owned();
                        // 已卸载 / 从未安装过的 cask 不应让整个卸载任务失败（job-22 的异常）。
                        let installed = Command::new(&brew)
                            .args(["list", "--cask", cask])
                            .output()
                            .map(|output| output.status.success())
                            .unwrap_or(false);
                        if installed {
                            utils::run_command(&brew, &["uninstall", "--cask", cask])?;
                        } else {
                            utils::warn(&format!("Homebrew 中未安装 cask {cask}，跳过卸载"));
                        }
                    }
                    _ => {
                        let args = match manager {
                            PackageManager::Brew | PackageManager::Port | PackageManager::Scoop => {
                                vec![
                                    "uninstall",
                                    manager.package_name(tool, request.java_version),
                                ]
                            }
                            PackageManager::Winget => vec![
                                "uninstall",
                                "--id",
                                manager.package_name(tool, request.java_version),
                                "--exact",
                                "--disable-interactivity",
                            ],
                            PackageManager::Chocolatey => {
                                vec![
                                    "uninstall",
                                    manager.package_name(tool, request.java_version),
                                    "-y",
                                ]
                            }
                        };
                        let program = if manager == PackageManager::Port {
                            "sudo"
                        } else {
                            manager.executable()
                        };
                        let args: Vec<&str> = if manager == PackageManager::Port {
                            let mut full = vec!["port"];
                            full.extend_from_slice(&args);
                            full
                        } else {
                            args
                        };
                        utils::run_command(program, &args)?;
                    }
                }
            }
            BREW => uninstall_brew(manager)?,
            _ => unreachable!(),
        }
    }

    clean_shell_blocks(&targets)?;
    utils::success("所选目标已卸载，若命令仍可用请重新打开终端或检查是否有其它安装来源");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uninstall_options_carry_language_tags() {
        let info = status_info();
        let language_of = |id| {
            info.options
                .iter()
                .find(|item| item.id == id)
                .map(|item| item.language)
                .unwrap_or("")
        };
        assert_eq!(language_of(GO), "Go");
        assert_eq!(language_of(JAVA), "Java");
        assert_eq!(language_of(NODE), "Node");
        assert_eq!(language_of(RUST), "Rust");
        assert_eq!(language_of(FNM), "Node");
        assert_eq!(language_of(NVM), "Node");
        assert_eq!(language_of(NRM), "Node");
        assert_eq!(language_of(GO_G), "Go");
        assert_eq!(language_of(GO_GVM), "Go");
        assert_eq!(language_of(SDKMAN), "Java");
        assert_eq!(language_of(JABBA), "Java");
        assert_eq!(language_of(UV), "Python");
        assert_eq!(language_of(PYENV), "Python");
        assert_eq!(language_of(BREW), "");
    }

    #[test]
    fn xcode_is_never_a_target() {
        assert!(!known_target("xcode"));
        assert!(!known_target("clt"));
        assert!(known_target("brew"));
    }

    #[test]
    fn targets_are_deduplicated_and_ordered() {
        let request = UninstallRequest {
            manager: "brew".to_string(),
            java_version: 21,
            targets: vec![GO.to_string(), NRM.to_string(), GO.to_string()],
            brew_packages: vec![],
            versions: vec![],
            confirm_in_use: false,
            dry_run: true,
        };
        let validated = validate(&request).unwrap();
        assert_eq!(validated.targets, vec![NRM, GO]);
    }

    #[test]
    fn strip_block_is_idempotent() {
        let block = "# >>> devkit fnm >>>\neval x\n# <<< devkit fnm <<<";
        let once = strip_block(
            &format!("line\n{block}\n"),
            SHELL_BLOCKS[0].0,
            SHELL_BLOCKS[0].1,
        );
        let twice = strip_block(&once, SHELL_BLOCKS[0].0, SHELL_BLOCKS[0].1);
        assert!(!once.contains("devkit fnm"));
        assert_eq!(once, twice);
        assert!(once.contains("line"));
    }

    #[test]
    fn plan_excludes_xcode_and_mentions_dry_run() {
        let request = UninstallRequest {
            manager: "brew".to_string(),
            java_version: 21,
            targets: vec![GO.to_string()],
            brew_packages: vec![],
            versions: vec![],
            confirm_in_use: false,
            dry_run: true,
        };
        let plan = plan(&request).unwrap();
        assert!(plan.warnings.iter().any(|w| w.contains("Xcode")));
        assert!(plan.warnings.iter().any(|w| w.contains("预览模式")));
        assert!(plan.commands.iter().any(|c| c == "brew uninstall go"));
    }

    #[test]
    fn package_and_version_commands_reject_unsafe_tokens() {
        assert_eq!(
            brew_package_command("formula:git"),
            Some("brew uninstall --formula git".to_string())
        );
        assert_eq!(
            brew_package_command("cask:visual-studio-code"),
            Some("brew uninstall --cask visual-studio-code".to_string())
        );
        assert!(brew_package_command("formula:-rf").is_none());
        assert!(brew_package_command("formula:git;rm -rf /").is_none());
        assert!(
            version_uninstall_command(&VersionTarget {
                manager: "nvm".to_string(),
                version: "v22.22.3".to_string(),
            })
            .is_some()
        );
        assert!(
            version_uninstall_command(&VersionTarget {
                manager: "nvm".to_string(),
                version: "v22;rm".to_string(),
            })
            .is_none()
        );
    }

    #[test]
    fn uninstall_never_generates_interactive_g_prompt() {
        // 卸载 Go 版本：g uninstall 本身无交互；g self uninstall 才带 (Y/n) 提示，禁止出现。
        let command = version_uninstall_command(&VersionTarget {
            manager: "g".to_string(),
            version: "1.24.13".to_string(),
        })
        .unwrap();
        assert_eq!(command, "g uninstall 1.24.13");
        assert!(!command.contains("self uninstall"));

        let request = UninstallRequest {
            manager: "brew".to_string(),
            java_version: 21,
            targets: vec![GO_G.to_string()],
            brew_packages: vec![],
            versions: vec![],
            confirm_in_use: false,
            dry_run: true,
        };
        let plan = plan(&request).unwrap();
        for command in &plan.commands {
            assert!(
                !command.contains("self uninstall")
                    && !command.contains("(Y/n)")
                    && !command.contains("read "),
                "生成了交互式命令：{command}"
            );
        }
    }

    #[test]
    fn selective_package_and_version_uninstall_plan() {
        let request = UninstallRequest {
            manager: "brew".to_string(),
            java_version: 21,
            targets: vec![],
            brew_packages: vec!["formula:git".to_string()],
            versions: vec![
                VersionTarget {
                    manager: "nvm".to_string(),
                    version: "v22.22.3".to_string(),
                },
                VersionTarget {
                    manager: "sdkman".to_string(),
                    version: "17.0.20.1+1-tem".to_string(),
                },
            ],
            confirm_in_use: true,
            dry_run: true,
        };
        let plan = plan(&request).unwrap();
        assert!(
            plan.commands
                .iter()
                .any(|c| c.contains("nvm uninstall v22.22.3"))
        );
        assert!(
            plan.commands
                .iter()
                .any(|c| c.contains("sdk uninstall java 17.0.20.1+1-tem"))
        );
        assert!(
            plan.commands
                .iter()
                .any(|c| c == "brew uninstall --formula git")
        );
        assert!(plan.description.contains("3 项"));
        assert!(
            plan.warnings
                .iter()
                .any(|w| w.contains("保留对应的包管理器"))
        );
    }

    #[test]
    fn version_matches_handles_major_aliases() {
        assert!(version_matches("v16.20.2", "16"));
        assert!(version_matches("v16.20.2", "16.20.2"));
        assert!(version_matches("1.24.13", "1.24.13"));
        assert!(version_matches("temurin@17", "temurin@17"));
        assert!(!version_matches("v22.22.3", "16"));
        assert!(!version_matches("v16.20.2", "1.16"));
    }

    #[test]
    fn tool_of_manager_covers_version_directories() {
        assert_eq!(tool_of_manager("nvm"), Some(NVM));
        assert_eq!(tool_of_manager("sdkman"), Some(SDKMAN));
        // rustup 的工具链目录不属于任何会被整体删除的工具本体，不能去重。
        assert_eq!(tool_of_manager("rustup"), None);
    }

    #[test]
    fn preflight_plan_includes_shell_and_command_checks() {
        let plan = plan(&UninstallRequest {
            manager: "brew".to_string(),
            java_version: 21,
            targets: vec![],
            brew_packages: vec![],
            versions: vec![VersionTarget {
                manager: "uv".to_string(),
                version: "3.12.16".to_string(),
            }],
            confirm_in_use: false,
            dry_run: true,
        })
        .unwrap();
        assert!(!plan.preflight.shell.program.is_empty());
        assert!(plan.preflight.commands.iter().any(|item| item.name == "uv"));
        assert!(plan.commands.iter().any(|line| line.contains("环境预检")));
    }

    #[test]
    fn environment_status_covers_all_version_managers() {
        let info = environment_status();
        for name in [
            "brew", "npm", "fnm", "nvm", "g", "gvm", "sdk", "jabba", "uv", "pyenv", "rustup",
        ] {
            assert!(
                info.commands.iter().any(|item| item.name == name),
                "缺少 {name} 探测"
            );
            assert!(
                !info
                    .commands
                    .iter()
                    .find(|item| item.name == name)
                    .unwrap()
                    .fallback
                    .is_empty()
            );
        }
    }

    #[test]
    fn augmented_path_contains_user_tool_dirs() {
        let path = augmented_path();
        if let Ok(home) = utils::home_dir() {
            let text = home.to_string_lossy();
            assert!(path.contains(&format!("{text}/.local/bin")));
            assert!(path.contains(&format!("{text}/.cargo/bin")));
        }
    }
}
