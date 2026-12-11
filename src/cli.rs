use crate::manager::PackageManager;
use crate::platform;
use crate::tools::{self, Tool};
use crate::utils;
use anyhow::{Context, Result, bail};
use clap::Parser;

#[derive(Parser, Debug)]
#[command(
    name = "devkit",
    version,
    about = "一键安装 macOS / Windows 开发语言环境（Go、Java、Node.js、Rust）",
    long_about = None
)]
pub struct Opts {
    /// 要安装的工具，可多选，例如：devkit go node
    #[arg(value_enum)]
    pub tools: Vec<Tool>,

    /// 安装全部工具
    #[arg(long)]
    pub all: bool,

    /// 包管理器（不指定时使用当前系统默认值）
    #[arg(long, value_enum)]
    pub package_manager: Option<PackageManager>,

    /// 启动 Web 操作页面
    #[arg(long)]
    pub web: bool,

    /// Web 服务监听端口
    #[arg(long, default_value_t = 8787)]
    pub port: u16,

    /// 只打印将要执行的命令，不实际修改系统
    #[arg(long)]
    pub dry_run: bool,

    /// 跳过系统前置依赖（Xcode CLT / Homebrew / winget 检测）
    #[arg(long)]
    pub skip_system: bool,

    /// 跳过所有确认提示
    #[arg(short = 'y', long)]
    pub yes: bool,

    /// 列出支持的工具后退出
    #[arg(long)]
    pub list: bool,

    /// 要安装的 Java LTS 版本
    #[arg(long, value_parser = ["17", "21", "25"], default_value = "21")]
    pub java_version: String,
}

impl Opts {
    pub fn resolve_manager(&self) -> Result<PackageManager> {
        let manager = self
            .package_manager
            .unwrap_or_else(PackageManager::default_for_current_os);

        let valid = (manager.is_macos() && cfg!(target_os = "macos"))
            || (manager.is_windows() && cfg!(target_os = "windows"));

        if !valid {
            bail!(
                "包管理器 {} 不适用于当前系统（{}）",
                manager.label(),
                platform::current_os()
            );
        }
        Ok(manager)
    }
}

pub fn run(opts: Opts) -> Result<()> {
    utils::set_dry_run(opts.dry_run);
    tools::set_java_version(
        opts.java_version
            .parse()
            .unwrap_or(tools::DEFAULT_JAVA_VERSION),
    );

    if opts.list {
        print_supported();
        return Ok(());
    }

    if !platform::is_supported() {
        bail!("当前平台不受支持，本工具仅适用于 macOS 与 Windows");
    }

    let manager = opts.resolve_manager()?;
    let selected = choose_tools(&opts)?;

    println!("\n目标平台：{}", platform::current_os());
    println!("包管理器：{}", manager.label());
    println!(
        "待安装工具：{}",
        selected
            .iter()
            .map(|tool| tool.short_name())
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!("Java 版本：{} (LTS)", tools::java_version());

    if opts.dry_run {
        utils::warn("dry-run 模式：仅打印命令，不会修改系统");
    }

    if !opts.yes && !utils::confirm("确认开始安装？", true) {
        println!("已取消。");
        return Ok(());
    }

    if !opts.skip_system {
        platform::install_prerequisites(manager)?;
    } else {
        utils::warn("已跳过系统前置依赖检查");
    }

    for tool in selected {
        platform::install_tool(manager, tool)?;
    }

    println!();
    utils::success("全部安装完成！若命令暂时不可用，请重新打开终端。");
    Ok(())
}

fn print_supported() {
    println!("支持安装的工具：");
    for (index, tool) in Tool::ALL.iter().enumerate() {
        println!(
            "  {}. {} ({})",
            index + 1,
            tool.display_name(),
            tool.short_name()
        );
    }
    println!("\n支持的包管理器：");
    for manager in PackageManager::available_on_current_os() {
        println!("  {} — {}", manager.label(), manager.description());
    }
}

fn choose_tools(opts: &Opts) -> Result<Vec<Tool>> {
    if opts.all {
        return Ok(Tool::ALL.to_vec());
    }

    if !opts.tools.is_empty() {
        return Ok(dedup(&opts.tools));
    }

    print_supported();
    utils::info("请输入工具序号，多个用逗号分隔（如 1,3）；直接回车选择全部：");

    let answer = utils::read_line();
    if answer.is_empty() {
        return Ok(Tool::ALL.to_vec());
    }

    let mut selected = Vec::new();
    for part in answer.split(',') {
        let index: usize = part
            .trim()
            .parse()
            .with_context(|| format!("无效的工具序号：{}", part.trim()))?;

        if index == 0 || index > Tool::ALL.len() {
            bail!("序号 {index} 超出范围（1..={}）", Tool::ALL.len());
        }

        let tool = Tool::ALL[index - 1];
        if !selected.contains(&tool) {
            selected.push(tool);
        }
    }

    Ok(selected)
}

fn dedup(tools: &[Tool]) -> Vec<Tool> {
    let mut result = Vec::new();
    for tool in tools {
        if !result.contains(tool) {
            result.push(*tool);
        }
    }
    result
}
