// 部分辅助函数只在某个平台的安装分支中使用，按目标平台编译时会出现未使用告警。
#![allow(dead_code)]

use anyhow::{Context, Result, bail};
use colored::Colorize;
use std::env;
use std::io::{self, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

static DRY_RUN: AtomicBool = AtomicBool::new(false);
/// 用户取消标志：Web 任务串行执行，因此全局标志等价于「取消当前任务」。
static CANCEL_REQUESTED: AtomicBool = AtomicBool::new(false);
/// 当前正在运行的子进程 PID。取消时终止它们，避免杀掉 devkit 自身。
static ACTIVE_CHILDREN: OnceLock<Mutex<Vec<u32>>> = OnceLock::new();

/// Web 端日志接收器；CLI 模式下不设置。
pub type LogSink = Arc<dyn Fn(&str) + Send + Sync>;
static LOG_SINK: OnceLock<Mutex<Option<LogSink>>> = OnceLock::new();

pub fn set_log_sink(sink: Option<LogSink>) {
    let mut guard = LOG_SINK
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    *guard = sink;
}

fn push_log(line: &str) {
    let guard = LOG_SINK
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(sink) = guard.as_ref() {
        sink(line);
    }
}

pub fn set_dry_run(on: bool) {
    DRY_RUN.store(on, Ordering::Relaxed);
}

pub fn is_dry_run() -> bool {
    DRY_RUN.load(Ordering::Relaxed)
}

/// 顶部「网络环境」开关：overseas 表示走官方直连，其余（国内/缺省）走国内加速代理。
/// 参数来自请求的 network 字段；缺省按国内处理，保证老请求也走加速通道。
pub fn is_overseas(network: Option<&str>) -> bool {
    matches!(
        network.map(str::trim),
        Some("overseas") | Some("oversea") | Some("official")
    )
}

fn active_children() -> &'static Mutex<Vec<u32>> {
    ACTIVE_CHILDREN.get_or_init(|| Mutex::new(Vec::new()))
}

fn register_child(pid: u32) {
    if let Ok(mut children) = active_children().lock() {
        children.push(pid);
    }
}

fn unregister_child(pid: u32) {
    if let Ok(mut children) = active_children().lock() {
        children.retain(|value| *value != pid);
    }
}

/// 终止一个子进程及其后代。Unix 下子进程单独成组，杀进程组可避免留下 curl / brew 的孙进程。
fn terminate_process(pid: u32) {
    #[cfg(unix)]
    {
        let group = format!("-{pid}");
        let _ = Command::new("kill").args(["-TERM", &group]).status();
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .status();
    }
}

/// 标记取消并立即终止当前任务启动的子进程。
pub fn request_cancel() {
    CANCEL_REQUESTED.store(true, Ordering::SeqCst);
    let pids = active_children()
        .lock()
        .map(|children| children.clone())
        .unwrap_or_default();
    for pid in pids {
        terminate_process(pid);
    }
}

pub fn is_cancel_requested() -> bool {
    CANCEL_REQUESTED.load(Ordering::SeqCst)
}

/// 新任务开始前清空上一轮的取消标志。
pub fn reset_cancel() {
    CANCEL_REQUESTED.store(false, Ordering::SeqCst);
}

fn cancelled_error() -> anyhow::Error {
    anyhow::anyhow!("用户取消执行")
}

pub fn step(message: &str) {
    println!("\n{} {}", "==>".blue().bold(), message.bold());
    push_log(&format!("==> {message}"));
}

pub fn info(message: &str) {
    println!("{} {}", "·".cyan(), message);
    push_log(message);
}

pub fn success(message: &str) {
    println!("{} {}", "✓".green().bold(), message);
    push_log(&format!("✓ {message}"));
}

pub fn warn(message: &str) {
    println!("{} {}", "!".yellow().bold(), message);
    push_log(&format!("! {message}"));
}

/// 跨平台地判断某个可执行文件是否在 PATH 中。
pub fn command_exists(name: &str) -> bool {
    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };

    #[cfg(windows)]
    {
        let extensions: Vec<String> = env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
            .split(';')
            .filter(|ext| !ext.is_empty())
            .map(|ext| ext.to_ascii_lowercase())
            .collect();

        for dir in env::split_paths(&path_var) {
            for ext in &extensions {
                if dir.join(format!("{name}{ext}")).is_file() {
                    return true;
                }
            }
        }
        false
    }

    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;

        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if let Ok(meta) = candidate.metadata()
                && meta.is_file()
                && meta.permissions().mode() & 0o111 != 0
            {
                return true;
            }
        }
        false
    }
}

/// 构造一个把目录前置到现有 PATH 的值，仅供单个子命令使用。
/// 不修改进程全局环境：服务是多线程的，`set_var` 在这里不安全。
pub fn path_with_prefix(dir: &Path) -> String {
    let existing = env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![dir.to_path_buf()];
    paths.extend(env::split_paths(&existing));
    let joined = env::join_paths(paths).unwrap_or(existing);
    joined.to_string_lossy().into_owned()
}

fn displayed_command(program: &str, args: &[&str]) -> String {
    if args.is_empty() {
        program.to_string()
    } else {
        format!("{} {}", program, args.join(" "))
    }
}

/// 执行外部命令；失败时返回带有命令上下文的错误。
pub fn run_command(program: &str, args: &[&str]) -> Result<()> {
    run_command_env(program, args, &[])
}

/// 逐字节读取输出流，遇到 `\r`（进度条回车刷新）或 `\n` 即回调一行。
/// 这样下载进度能实时送到日志，而不是等命令结束才一次性出现。
fn stream_lines<R: Read, F: FnMut(&str)>(reader: &mut R, mut emit: F) {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        match byte[0] {
            b'\r' | b'\n' => {
                if !line.is_empty() {
                    let text = String::from_utf8_lossy(&line);
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        emit(trimmed);
                    }
                    line.clear();
                }
            }
            b => line.push(b),
        }
    }
    if !line.is_empty() {
        let text = String::from_utf8_lossy(&line);
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            emit(trimmed);
        }
    }
}

/// 把子进程的 stdout/stderr 按行实时转发到终端与 Web 日志。
fn stream_output<R: Read + Send + 'static>(reader: R) {
    let mut reader = BufReader::new(reader);
    stream_lines(&mut reader, |trimmed| {
        println!("  {trimmed}");
        push_log(trimmed);
    });
}

/// 执行外部命令，流式输出并同步写入终端与 Web 日志；可额外注入环境变量。
pub fn run_command_env(program: &str, args: &[&str], envs: &[(&str, &str)]) -> Result<()> {
    let command = displayed_command(program, args);

    if is_cancel_requested() {
        return Err(cancelled_error());
    }

    if is_dry_run() {
        let line = format!("[dry-run] {command}");
        println!("{} {}", "[dry-run]".yellow(), command.dimmed());
        push_log(&line);
        return Ok(());
    }

    println!("{} {}", "$".green(), command.dimmed());
    push_log(&format!("$ {command}"));

    let mut process = Command::new(program);
    process.args(args);
    // brew 默认每次 install 都会 auto-update 拉元数据，是安装慢的主因。
    // 本工具已通过镜像域加速元数据与 bottle，故关闭它；源切换任务会显式跑 brew update。
    if program == "brew" {
        process.env("HOMEBREW_NO_AUTO_UPDATE", "1");
        process.env("HOMEBREW_NO_ANALYTICS", "1");
        // 当 devkit 服务运行在沙盒环境（如 WorkBuddy 的 Bash 沙盒）中时，brew 再调用
        // sandbox-exec 会因嵌套沙盒被拒：sandbox-exec: sandbox_apply: Operation not permitted。
        // Homebrew 官方支持该变量跳过自身沙盒；bottle 是预编译包，不影响安装结果。
        process.env("HOMEBREW_NO_SANDBOX", "1");
    }
    for (key, value) in envs {
        process.env(key, value);
    }

    // 单独建进程组，取消时能连同命令启动的 shell / curl 等后代一起终止。
    #[cfg(unix)]
    process.process_group(0);

    // 所有外部命令都禁止从 stdin 读取：后台服务 / 双击启动的应用没有终端，
    // 一旦某个工具弹出 `(Y/n)` 之类的交互确认就会永久挂起。确认统一由网页完成。
    process.stdin(Stdio::null());
    process.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = process
        .spawn()
        .with_context(|| format!("无法执行命令 `{program}`，请确认它已安装且在 PATH 中"))?;
    let pid = child.id();
    register_child(pid);
    // 关闭「spawn 后、登记前」的竞态：若取消已发生，立刻杀掉刚启动的进程。
    if is_cancel_requested() {
        terminate_process(pid);
        unregister_child(pid);
        return Err(cancelled_error());
    }

    let stdout = child.stdout.take().expect("stdout 已设为 piped");
    let stderr = child.stderr.take().expect("stderr 已设为 piped");
    let stdout_thread = thread::spawn(move || stream_output(stdout));
    let stderr_thread = thread::spawn(move || stream_output(stderr));

    let wait_result = child
        .wait()
        .with_context(|| format!("等待命令 `{program}` 结束失败"));
    unregister_child(pid);
    if is_cancel_requested() {
        return Err(cancelled_error());
    }
    let status = wait_result?;
    let _ = stdout_thread.join();
    let _ = stderr_thread.join();

    if !status.success() {
        bail!("命令执行失败：{command}\n退出码：{:?}", status.code());
    }

    Ok(())
}

/// 执行一条允许失败的非关键命令（例如重复添加 scoop bucket）。
pub fn run_command_soft(program: &str, args: &[&str]) -> bool {
    match run_command(program, args) {
        Ok(()) => true,
        Err(error) => {
            warn(&format!("以下步骤未成功，已忽略：{error}"));
            false
        }
    }
}

/// 静默探测一条命令能否成功执行（用于检查前置依赖是否就绪）。
pub fn run_command_checked(program: &str, args: &[&str]) -> bool {
    let command = displayed_command(program, args);

    if is_cancel_requested() {
        return false;
    }
    if is_dry_run() {
        println!("{} {}", "[dry-run]".yellow(), command.dimmed());
        return true;
    }

    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// 下载时使用的浏览器 UA：部分国内镜像（如中科大）会直接拒绝 curl 的默认 UA（403）。
pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0 Safari/537.36";

/// 使用 curl（macOS / 新版 Windows 自带）下载文件，失败时回退到 PowerShell。
pub fn download_file(url: &str, destination: &Path) -> Result<()> {
    let target = destination.to_string_lossy();

    if is_dry_run() {
        let line = format!("下载 {url} -> {target}");
        println!("{} {}", "[dry-run]".yellow(), line.dimmed());
        push_log(&format!("[dry-run] {line}"));
        return Ok(());
    }

    if command_exists("curl") {
        run_command(
            "curl",
            &[
                "-fL",
                "--retry",
                "3",
                "--connect-timeout",
                "20",
                "-A",
                BROWSER_USER_AGENT,
                "-o",
                target.as_ref(),
                url,
            ],
        )
    } else {
        let script = format!(
            "Invoke-WebRequest -Uri '{url}' -OutFile '{}' -UseBasicParsing",
            target.replace('\'', "''")
        );
        run_command("powershell", &["-NoProfile", "-Command", &script])
    }
}

/// 依次尝试多个下载地址（原始地址 + 国内加速代理），任一成功即返回。
/// 用 --speed-time/--speed-limit 让停滞下载快速失败，以便切换到下一个地址。
/// 返回实际成功的地址，便于日志透明展示走了哪条通道。
pub fn download_file_with_fallback(urls: &[String], destination: &Path) -> Result<String> {
    let target = destination.to_string_lossy();

    if is_dry_run() {
        let line = format!("将依次尝试下载 {} -> {}", urls.join(" / "), target);
        println!("{} {}", "[dry-run]".yellow(), line.dimmed());
        push_log(&format!("[dry-run] {line}"));
        return Ok(urls.first().cloned().unwrap_or_default());
    }

    if !command_exists("curl") {
        // Windows 回退：'urls' 一般只含一个 PowerShell 可用地址。
        let url = urls.first().with_context(|| "没有可用的下载地址")?;
        download_file(url, destination)?;
        return Ok(url.clone());
    }

    let mut last_error = String::new();
    for url in urls {
        if is_cancel_requested() {
            return Err(cancelled_error());
        }
        info(&format!("尝试下载：{url}"));
        let mut process = Command::new("curl");
        process
            .args([
                "-fL",
                "--retry",
                "3",
                "--retry-delay",
                "2",
                "--connect-timeout",
                "15",
                "--max-time",
                "120",
                "--speed-time",
                "15",
                "--speed-limit",
                "30720",
                "-A",
                BROWSER_USER_AGENT,
                "-o",
                target.as_ref(),
                url,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        process.process_group(0);
        let mut child = match process.spawn() {
            Ok(child) => child,
            Err(error) => {
                last_error = format!("{url} curl 启动失败：{error}");
                warn(&format!("{last_error}，尝试下一个地址"));
                continue;
            }
        };
        let pid = child.id();
        register_child(pid);
        if is_cancel_requested() {
            terminate_process(pid);
            unregister_child(pid);
            return Err(cancelled_error());
        }
        let wait_result = child.wait();
        unregister_child(pid);
        if is_cancel_requested() {
            return Err(cancelled_error());
        }
        let result = wait_result.with_context(|| format!("等待 curl 下载 {url} 结束失败"));
        match result {
            Ok(status) if status.success() => return Ok(url.clone()),
            Ok(status) => {
                last_error = format!("{url} 下载失败（curl 退出码 {:?}）", status.code());
            }
            Err(error) => {
                last_error = format!("{url} curl 启动失败：{error}");
            }
        }
        warn(&format!("{last_error}，尝试下一个地址"));
    }
    bail!("所有下载地址均失败：{last_error}")
}

/// 临时文件路径，用于存放安装脚本。
pub fn temp_path(name: &str) -> PathBuf {
    env::temp_dir().join(format!("devkit-{name}"))
}

/// 把目录加到当前进程的 PATH 前面，使后续安装步骤能找到刚装好的命令。
pub fn prepend_path(directory: &Path) {
    if is_dry_run() {
        return;
    }

    let current = env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![directory.to_path_buf()];
    paths.extend(env::split_paths(&current));

    if let Ok(joined) = env::join_paths(paths) {
        // SAFETY: 安装任务由单个阻塞任务串行执行，此处没有其他线程并发读取 PATH。
        unsafe { env::set_var("PATH", joined) };
    }
}

pub fn home_dir() -> Result<PathBuf> {
    #[cfg(windows)]
    let key = "USERPROFILE";
    #[cfg(not(windows))]
    let key = "HOME";

    env::var_os(key)
        .map(PathBuf::from)
        .with_context(|| format!("无法读取环境变量 {key}"))
}

pub fn read_line() -> String {
    let mut buffer = String::new();
    let _ = io::stdin().read_line(&mut buffer);
    buffer.trim().to_string()
}

pub fn confirm(prompt: &str, default_yes: bool) -> bool {
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    print!("{} {} ", prompt, hint.dimmed());
    let _ = io::stdout().flush();

    match read_line().to_ascii_lowercase().as_str() {
        "" => default_yes,
        "y" | "yes" => true,
        "n" | "no" => false,
        _ => default_yes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_terminates_running_child() {
        use std::time::{Duration, Instant};

        reset_cancel();
        assert!(!is_cancel_requested());
        let handle = thread::spawn(|| run_command("sleep", &["5"]));

        // 等待子进程登记到取消注册表，再触发取消。
        for _ in 0..200 {
            let registered = active_children()
                .lock()
                .map(|children| !children.is_empty())
                .unwrap_or(false);
            if registered {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        request_cancel();
        assert!(is_cancel_requested());

        let started = Instant::now();
        let result = handle.join().expect("执行线程不应 panic");
        assert!(result.is_err(), "取消后命令应当中止");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "子进程应在取消后快速退出"
        );
        assert!(active_children().lock().unwrap().is_empty());
        reset_cancel();
        assert!(!is_cancel_requested());
    }

    #[test]
    fn stream_lines_splits_newlines_and_progress() {
        let input = b"==> Downloading\nprogress 10%\rprogress 50%\rprogress 100%\r\n==> Pouring\n";
        let mut lines = Vec::new();
        stream_lines(&mut &input[..], |line| lines.push(line.to_string()));
        assert_eq!(
            lines,
            vec![
                "==> Downloading",
                "progress 10%",
                "progress 50%",
                "progress 100%",
                "==> Pouring",
            ]
        );
    }

    #[test]
    fn stream_lines_ignores_empty_fragments() {
        let input = b"\n\r   \r\ndone";
        let mut lines = Vec::new();
        stream_lines(&mut &input[..], |line| lines.push(line.to_string()));
        assert_eq!(lines, vec!["done"]);
    }
}
