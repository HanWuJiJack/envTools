use crate::brew_source::{self, BrewSourceRequest};
use crate::git::{self, GitInstallRequest};
use crate::go::{self, GoPlan, GoRequest};
use crate::java::{self, JavaPlan, JavaRequest};
use crate::manager::PackageManager;
use crate::maven::{self, MavenPlan, MavenRequest};
use crate::node::{self, NodePlan};
use crate::platform;
use crate::python::{self, PythonPlan, PythonRequest};
use crate::sources;
use crate::system::{self, BrewInstallRequest, XcodeInstallRequest};
use crate::tools::{self, Tool};
use crate::uninstall::{self, UninstallRequest};
use crate::update::{self, UpdateRequest};
use crate::utils::{self, LogSink};
use crate::versions;
use anyhow::{Result, bail};
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;

/// 编译期嵌入的前端资源（由 build.rs 扫描 web/dist 生成）。
mod embedded_assets {
    include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));
}

#[derive(Clone, Default)]
struct AppState {
    jobs: Arc<Mutex<HashMap<String, Job>>>,
    running: Arc<AtomicBool>,
    next_id: Arc<AtomicU64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum JobStatus {
    #[serde(rename = "running")]
    Running,
    #[serde(rename = "succeeded")]
    Succeeded,
    #[serde(rename = "failed")]
    Failed,
    #[serde(rename = "cancelled")]
    Cancelled,
}

impl JobStatus {
    fn as_str(self) -> &'static str {
        match self {
            JobStatus::Running => "running",
            JobStatus::Succeeded => "succeeded",
            JobStatus::Failed => "failed",
            JobStatus::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    status: JobStatus,
    logs: Vec<String>,
    error: Option<String>,
    /// 任务标题，便于在历史列表中辨识。
    title: String,
    /// Unix 秒，用于排序与展示时间。
    created_at: u64,
}

/// 历史列表项：不含完整日志，避免列表响应过大。
#[derive(Serialize)]
struct JobSummary {
    id: String,
    status: &'static str,
    title: String,
    created_at: u64,
    log_count: usize,
    error: Option<String>,
}

#[derive(Serialize)]
struct ManagerInfo {
    id: &'static str,
    label: &'static str,
    description: &'static str,
    installed: bool,
    recommended: bool,
    /// 每个工具对应的实际包名，随 Java 版本变化。
    packages: BTreeMap<String, String>,
    /// Node 流程中安装 fnm 的命令。
    node_command: String,
}

#[derive(Serialize)]
struct ToolInfo {
    id: &'static str,
    name: &'static str,
    installed: bool,
}

#[derive(Serialize)]
struct StatusResponse {
    os: &'static str,
    managers: Vec<ManagerInfo>,
    tools: Vec<ToolInfo>,
    node: node::StatusInfo,
    go: go::StatusInfo,
    java: java::StatusInfo,
    python: python::StatusInfo,
    maven: maven::StatusInfo,
    mac: Option<platform::MacInfo>,
    brew_source: brew_source::StatusInfo,
    system: system::SystemStatus,
    git: git::StatusInfo,
    uninstall: uninstall::StatusInfo,
    update: update::StatusInfo,
}

#[derive(Deserialize)]
struct StatusQuery {
    java_version: Option<u32>,
}

#[derive(Deserialize)]
struct InstallRequest {
    manager: String,
    tools: Vec<String>,
    #[serde(default = "default_java_version")]
    java_version: u32,
    #[serde(default)]
    skip_system: bool,
    #[serde(default)]
    dry_run: bool,
    /// 用户主动选择的 Homebrew 源 id；使用 brew 时必填，不接受默认。
    #[serde(default)]
    brew_source: Option<String>,
}

fn default_java_version() -> u32 {
    tools::DEFAULT_JAVA_VERSION
}

#[derive(Serialize)]
struct InstallAccepted {
    id: String,
    status: &'static str,
}

#[derive(Serialize)]
struct JobResponse {
    /// 任务 id：前端下拉框回显、轮询判定、恢复任务都依赖该字段。
    id: String,
    status: &'static str,
    logs: Vec<String>,
    error: Option<String>,
    title: String,
    created_at: u64,
}

#[derive(Clone, Copy)]
enum NodeAction {
    Setup,
    Version,
    Source,
}

#[derive(Clone, Copy)]
enum GoAction {
    Setup,
    Version,
    Source,
}

#[derive(Clone, Copy)]
enum JavaAction {
    Setup,
    Version,
    Source,
}

#[derive(Clone, Copy)]
enum PythonAction {
    Setup,
    Version,
    Source,
}

#[derive(Clone, Copy)]
enum MavenAction {
    /// 完整安装（本体 + settings.xml 镜像 + shell 配置）。
    Setup,
    /// 仅重写 settings.xml 镜像。
    Switch,
}

enum JobKind {
    Install {
        manager: PackageManager,
        tools_to_install: Vec<Tool>,
        java_version: u32,
        skip_system: bool,
        dry_run: bool,
        brew_source: Option<String>,
    },
    Node {
        action: NodeAction,
        plan: NodePlan,
        dry_run: bool,
    },
    Go {
        action: GoAction,
        request: GoRequest,
        dry_run: bool,
    },
    Java {
        action: JavaAction,
        request: JavaRequest,
        dry_run: bool,
    },
    Python {
        action: PythonAction,
        request: PythonRequest,
        dry_run: bool,
    },
    Maven {
        action: MavenAction,
        request: MavenRequest,
        dry_run: bool,
    },
    BrewSource {
        request: BrewSourceRequest,
        dry_run: bool,
    },
    SystemClt {
        dry_run: bool,
    },
    SystemXcode {
        request: XcodeInstallRequest,
        dry_run: bool,
    },
    SystemBrew {
        request: BrewInstallRequest,
        dry_run: bool,
    },
    SystemGit {
        request: GitInstallRequest,
        dry_run: bool,
    },
    Uninstall {
        request: UninstallRequest,
        dry_run: bool,
    },
    Update {
        request: UpdateRequest,
        dry_run: bool,
    },
}

#[derive(Deserialize)]
struct NodeRequest {
    #[serde(flatten)]
    plan: NodePlan,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Deserialize)]
struct GoPlanQuery {
    manager: Option<String>,
    version_manager: Option<String>,
    go_version: Option<String>,
    mirror: Option<String>,
    install_method: Option<String>,
    network: Option<String>,
}

#[derive(Deserialize)]
struct JavaPlanQuery {
    manager: Option<String>,
    version_manager: Option<String>,
    java_version: Option<u32>,
    /// 精确发行版标识，如 21.0.13-tem / temurin@21.0.13；为空按大版本生成默认值。
    dist_version: Option<String>,
    mirror: Option<String>,
    install_method: Option<String>,
    network: Option<String>,
}

#[derive(Deserialize)]
struct PythonPlanQuery {
    manager: Option<String>,
    version_manager: Option<String>,
    python_version: Option<String>,
    mirror: Option<String>,
    install_method: Option<String>,
    network: Option<String>,
}

#[derive(Deserialize)]
struct NodePlanQuery {
    manager: Option<String>,
    version_manager: Option<String>,
    node_version: Option<String>,
    registry: Option<String>,
    brew_source: Option<String>,
    fnm_install_method: Option<String>,
    network: Option<String>,
}

#[derive(Deserialize)]
struct PlanQuery {
    manager: String,
    tool: String,
    java_version: Option<u32>,
}

#[derive(Serialize)]
struct PlanResponse {
    description: String,
    features: Vec<String>,
    commands: Vec<String>,
}

/// 日志持久化目录：放在用户主目录下，避免项目重建时丢失。
fn jobs_dir() -> Result<PathBuf> {
    Ok(utils::home_dir()?.join(".devkit").join("jobs"))
}

fn job_file(id: &str) -> Result<PathBuf> {
    Ok(jobs_dir()?.join(format!("{id}.json")))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn persist_job(id: &str, job: &Job) {
    let Some(path) = job_file(id).ok() else {
        return;
    };
    if let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return;
    }
    if let Ok(json) = serde_json::to_string(job) {
        let _ = fs::write(path, json);
    }
}

/// 启动时从磁盘恢复历史任务；上次运行中被中断的任务标记为失败。
fn restore_jobs() -> (HashMap<String, Job>, u64) {
    let mut restored = HashMap::new();
    let mut max_id = 0u64;

    if let Ok(dir) = jobs_dir()
        && let Ok(entries) = fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(mut job) = serde_json::from_str::<Job>(&content) else {
                continue;
            };
            if let Some(number) = stem
                .strip_prefix("job-")
                .and_then(|n| n.parse::<u64>().ok())
            {
                max_id = max_id.max(number);
            }
            if job.status == JobStatus::Running {
                job.status = JobStatus::Failed;
                job.error = Some("服务重启导致任务中断，请重新执行".to_string());
                job.logs
                    .push("! 服务重启导致任务中断，请重新执行".to_string());
                persist_job(stem, &job);
            }
            restored.insert(stem.to_string(), job);
        }
    }

    (restored, max_id)
}

pub async fn serve(port: u16) -> Result<()> {
    if !platform::is_supported() {
        bail!("当前平台不受支持，本工具仅适用于 macOS 与 Windows");
    }

    // 每次启动 devkit（打开软件）读取一次 xcodereleases.com 数据，筛选当前系统可用版本。
    system::warm_xcode_catalog();
    // 同时预热 Git for Windows 版本目录（国内镜像，失败时本地缓存/内置表兜底）。
    git::warm_catalog();

    let (jobs, max_id) = restore_jobs();
    let state = AppState {
        jobs: Arc::new(Mutex::new(jobs)),
        running: Arc::new(AtomicBool::new(false)),
        next_id: Arc::new(AtomicU64::new(max_id)),
    };

    let api = Router::new()
        .route("/status", get(status))
        .route("/install", post(install))
        .route("/plan", get(tool_plan))
        .route("/node/plan", get(node_plan))
        .route("/node/setup", post(node_setup))
        .route("/node/version", post(node_version))
        .route("/node/source", post(node_source))
        .route("/go/plan", get(go_plan))
        .route("/go/setup", post(go_setup))
        .route("/go/version", post(go_version))
        .route("/go/source", post(go_source))
        .route("/java/plan", get(java_plan))
        .route("/java/setup", post(java_setup))
        .route("/java/version", post(java_version))
        .route("/java/source", post(java_source))
        .route("/maven/plan", get(maven_plan))
        .route("/maven/setup", post(maven_setup))
        .route("/maven/switch", post(maven_switch))
        .route("/python/plan", get(python_plan))
        .route("/python/setup", post(python_setup))
        .route("/python/version", post(python_version))
        .route("/python/source", post(python_source))
        .route("/brew-source/plan", get(brew_source_plan))
        .route("/brew-source/apply", post(brew_source_apply))
        .route("/system/clt/plan", get(system_clt_plan))
        .route("/system/clt/install", post(system_clt_install))
        .route("/system/xcode/plan", post(system_xcode_plan))
        .route("/system/xcode/install", post(system_xcode_install))
        .route("/system/brew/plan", post(system_brew_plan))
        .route("/system/brew/install", post(system_brew_install))
        .route("/system/git/plan", post(system_git_plan))
        .route("/system/git/install", post(system_git_install))
        .route("/uninstall/status", get(uninstall_status))
        .route("/uninstall/packages", get(uninstall_packages))
        .route("/uninstall/preflight", get(uninstall_preflight))
        .route("/uninstall/plan", post(uninstall_plan))
        .route("/uninstall/execute", post(uninstall_execute))
        .route("/update/status", get(update_status))
        .route("/update/plan", post(update_plan))
        .route("/update/execute", post(update_execute))
        .route("/versions/{language}", get(language_versions))
        .route("/sources/check", get(sources_check))
        .route("/jobs", get(jobs_history).delete(delete_all_jobs))
        .route("/jobs/{id}", get(job).delete(delete_job))
        .route("/jobs/{id}/cancel", post(cancel_job));

    let router = Router::new()
        .nest("/api", api)
        .fallback(static_files)
        .with_state(state);

    // 只监听本机，避免安装接口暴露到局域网。
    let address = format!("127.0.0.1:{port}");
    let listener = TcpListener::bind(&address).await?;
    println!("\n  devkit Web 界面已启动： http://localhost:{port}\n");

    axum::serve(listener, router).await?;
    Ok(())
}

async fn status(Query(query): Query<StatusQuery>) -> Json<StatusResponse> {
    let java_version = query.java_version.unwrap_or(tools::DEFAULT_JAVA_VERSION);

    let managers = PackageManager::available_on_current_os()
        .into_iter()
        .map(|manager| {
            let packages = Tool::ALL
                .iter()
                .map(|tool| {
                    (
                        tool.short_name().to_string(),
                        manager.package_name(*tool, java_version).to_string(),
                    )
                })
                .collect();

            ManagerInfo {
                id: manager.id(),
                label: manager.label(),
                description: manager.description(),
                installed: utils::command_exists(manager.executable()),
                recommended: manager == PackageManager::default_for_current_os(),
                packages,
                node_command: node::fnm_install_display(manager, None, false),
            }
        })
        .collect();

    let tools = Tool::ALL
        .iter()
        .map(|tool| ToolInfo {
            id: tool.short_name(),
            name: tool.display_name(),
            installed: tool_installed(*tool),
        })
        .collect();

    Json(StatusResponse {
        os: platform::current_os(),
        managers,
        tools,
        node: node::status_info(),
        go: go::status_info(),
        java: java::status_info(),
        python: python::status_info(),
        maven: maven::status_info(),
        mac: platform::mac_info(),
        brew_source: brew_source::status_info(),
        system: system::status_info(),
        git: git::status_info(),
        uninstall: uninstall::status_info(),
        update: update::status_info(),
    })
}

fn tool_installed(tool: Tool) -> bool {
    match tool {
        Tool::Go => utils::command_exists("go"),
        Tool::Java => utils::command_exists("java"),
        Tool::Node => utils::command_exists("node"),
        Tool::Python => utils::command_exists("python3") || utils::command_exists("python"),
        Tool::Rust => utils::command_exists("cargo"),
    }
}

async fn install(
    State(state): State<AppState>,
    Json(payload): Json<InstallRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    let manager = PackageManager::parse_id(&payload.manager).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "未知的包管理器" })),
        )
    })?;

    let valid = (manager.is_macos() && cfg!(target_os = "macos"))
        || (manager.is_windows() && cfg!(target_os = "windows"));
    if !valid {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("包管理器 {} 不适用于当前系统", manager.label()) })),
        ));
    }

    // 使用 Homebrew 时，源必须由用户主动选择，绝不套用默认值。
    let brew_source = if manager == PackageManager::Brew {
        let chosen = payload.brew_source.as_deref().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "请先主动选择 Homebrew 源，再开始安装" })),
            )
        })?;
        if brew_source::BrewSource::parse(chosen).is_none() {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("未知的 Homebrew 源：{chosen}") })),
            ));
        }
        Some(chosen.to_string())
    } else {
        None
    };

    let mut selected = Vec::new();
    for value in payload.tools {
        let tool = match value.as_str() {
            "go" => Tool::Go,
            "java" => Tool::Java,
            "node" => Tool::Node,
            "python" => Tool::Python,
            "rust" => Tool::Rust,
            _ => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": format!("未知的工具：{value}") })),
                ));
            }
        };
        if !selected.contains(&tool) {
            selected.push(tool);
        }
    }

    if selected.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "请至少选择一个工具" })),
        ));
    }

    // java_version 只对 Java 有意义：只装 Rust / Go 时，页面残留的 Java 16 等值
    // 不应让整个安装请求 400 失败（与 /api/*/plan 的校验保持一致）。
    if selected.contains(&Tool::Java) && ![17, 21, 25].contains(&payload.java_version) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Java 版本仅支持 17 / 21 / 25" })),
        ));
    }

    submit_job(
        state,
        JobKind::Install {
            manager,
            tools_to_install: selected,
            java_version: payload.java_version,
            skip_system: payload.skip_system,
            dry_run: payload.dry_run,
            brew_source,
        },
    )
}

async fn tool_plan(
    Query(query): Query<PlanQuery>,
) -> Result<Json<PlanResponse>, (StatusCode, Json<Value>)> {
    let manager = PackageManager::parse_id(&query.manager).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "未知的包管理器" })),
        )
    })?;

    let java_version = query.java_version.unwrap_or(tools::DEFAULT_JAVA_VERSION);

    let tool = match query.tool.as_str() {
        "go" => Tool::Go,
        "java" => Tool::Java,
        "node" => Tool::Node,
        "rust" => Tool::Rust,
        _ => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "未知的语言" })),
            ));
        }
    };

    // java_version 只对 Java 工具有意义。此前无条件校验会让 Rust/Go 等预览也因
    // 残留的 Java 版本（如用户刚装过 Java 16）而 400 报错、命令生成失败。
    if tool == Tool::Java && ![17, 21, 25].contains(&java_version) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Java 版本仅支持 17 / 21 / 25" })),
        ));
    }

    let (description, features, verify_command) = match tool {
        Tool::Go => (
            "安装官方 Go 工具链，立即获得 go 命令与模块化依赖管理能力。".to_string(),
            vec![
                "Go 编译器、标准库与 gofmt 格式化工具".to_string(),
                "go mod 依赖管理与模块代理配置能力".to_string(),
                "安装后可直接编译和运行 Go 项目".to_string(),
            ],
            "go version",
        ),
        Tool::Java => (
            format!("安装 Eclipse Temurin JDK {java_version}（LTS），包含运行时与编译器。"),
            vec![
                "java / javac 命令行工具".to_string(),
                format!("长期支持版本 {java_version}（LTS）"),
                "由安装包配置系统路径，安装后可运行 Java 项目".to_string(),
            ],
            "java -version",
        ),
        Tool::Rust => (
            "安装 Rust 工具链，包含编译器 rustc 与包管理器 cargo。".to_string(),
            vec![
                "rustc 编译器与标准库".to_string(),
                "cargo 依赖管理、构建与测试工具".to_string(),
                "可直接创建和构建 Cargo 项目".to_string(),
            ],
            "cargo --version",
        ),
        Tool::Node => (
            "Node.js 使用 fnm + nrm 专项流程，请查看该语言的专属步骤。".to_string(),
            vec![
                "fnm 负责 Node 版本与目录自动切换".to_string(),
                "nrm 负责 npm 源切换".to_string(),
            ],
            "node -v",
        ),
        Tool::Python => (
            "Python 使用 uv / pyenv 专项流程，请查看该语言的专属步骤。".to_string(),
            vec![
                "uv 极速管理解释器版本、虚拟环境与依赖（替代 pip/venv/pyenv）".to_string(),
                "pyenv 作为成熟的备选版本工具".to_string(),
            ],
            "python3 --version",
        ),
    };

    let commands = vec![
        manager.install_command(tool, java_version),
        verify_command.to_string(),
    ];

    Ok(Json(PlanResponse {
        description,
        features,
        commands,
    }))
}

async fn node_plan(
    Query(query): Query<NodePlanQuery>,
) -> Result<Json<node::PlanInfo>, (StatusCode, Json<Value>)> {
    let manager = PackageManager::parse_id(
        query
            .manager
            .as_deref()
            .unwrap_or_else(|| PackageManager::default_for_current_os().id()),
    )
    .ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "未知的包管理器" })),
        )
    })?;

    let version_manager = node::VersionManager::parse(
        query.version_manager.as_deref().unwrap_or("fnm"),
    )
    .ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "未知的版本管理工具" })),
        )
    })?;

    let version = query.node_version.as_deref().unwrap_or("22");
    let registry = query.registry.as_deref().unwrap_or("npm");

    let plan = NodePlan {
        manager: manager.id().to_string(),
        version_manager: version_manager.id().to_string(),
        node_version: version.to_string(),
        registry: registry.to_string(),
        brew_source: query.brew_source.clone(),
        fnm_install_method: query.fnm_install_method.clone(),
        network: query.network.clone(),
        skip_system: false,
    };
    if let Err(error) = node::validate(&plan) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        ));
    }

    let fnm_method = plan
        .fnm_install_method
        .as_deref()
        .and_then(crate::node::FnmInstallMethod::parse);
    Ok(Json(node::plan(
        manager,
        version_manager,
        version,
        registry,
        fnm_method,
        utils::is_overseas(query.network.as_deref()),
    )))
}

async fn node_setup(
    State(state): State<AppState>,
    Json(payload): Json<NodeRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    submit_node(state, NodeAction::Setup, payload).await
}

async fn node_version(
    State(state): State<AppState>,
    Json(payload): Json<NodeRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    submit_node(state, NodeAction::Version, payload).await
}

async fn node_source(
    State(state): State<AppState>,
    Json(payload): Json<NodeRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    submit_node(state, NodeAction::Source, payload).await
}

async fn go_plan(
    Query(query): Query<GoPlanQuery>,
) -> Result<Json<go::PlanInfo>, (StatusCode, Json<Value>)> {
    let manager = query
        .manager
        .as_deref()
        .unwrap_or_else(|| PackageManager::default_for_current_os().id());
    if PackageManager::parse_id(manager).is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "未知的包管理器" })),
        ));
    }
    let request = GoRequest {
        plan: GoPlan {
            manager: manager.to_string(),
            version_manager: query
                .version_manager
                .clone()
                .unwrap_or_else(|| "g".to_string()),
            go_version: query
                .go_version
                .clone()
                .unwrap_or_else(|| "1.24.0".to_string()),
            mirror: query.mirror.clone(),
            install_method: query.install_method.clone(),
            network: query.network.clone(),
            skip_system: false,
        },
        dry_run: true,
    };
    go::plan(&request).map(Json).map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        )
    })
}

async fn go_setup(
    State(state): State<AppState>,
    Json(payload): Json<GoRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    submit_go(state, GoAction::Setup, payload).await
}

async fn go_version(
    State(state): State<AppState>,
    Json(payload): Json<GoRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    submit_go(state, GoAction::Version, payload).await
}

async fn go_source(
    State(state): State<AppState>,
    Json(payload): Json<GoRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    submit_go(state, GoAction::Source, payload).await
}

async fn submit_go(
    state: AppState,
    action: GoAction,
    payload: GoRequest,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    if let Err(error) = go::validate(&payload) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        ));
    }
    let dry_run = payload.dry_run;
    submit_job(
        state,
        JobKind::Go {
            action,
            request: payload,
            dry_run,
        },
    )
}

async fn java_plan(
    Query(query): Query<JavaPlanQuery>,
) -> Result<Json<java::PlanInfo>, (StatusCode, Json<Value>)> {
    let manager = query
        .manager
        .as_deref()
        .unwrap_or_else(|| PackageManager::default_for_current_os().id());
    if PackageManager::parse_id(manager).is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "未知的包管理器" })),
        ));
    }
    let version_manager = query
        .version_manager
        .clone()
        .unwrap_or_else(|| "jabba".to_string());
    let request = JavaRequest {
        plan: JavaPlan {
            manager: manager.to_string(),
            version_manager,
            java_version: query.java_version.unwrap_or(tools::DEFAULT_JAVA_VERSION),
            dist_version: query.dist_version.clone(),
            mirror: query.mirror.clone(),
            install_method: query.install_method.clone(),
            network: query.network.clone(),
            skip_system: false,
        },
        dry_run: true,
    };
    java::plan(&request).map(Json).map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        )
    })
}

async fn java_setup(
    State(state): State<AppState>,
    Json(payload): Json<JavaRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    submit_java(state, JavaAction::Setup, payload).await
}

async fn java_version(
    State(state): State<AppState>,
    Json(payload): Json<JavaRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    submit_java(state, JavaAction::Version, payload).await
}

async fn java_source(
    State(state): State<AppState>,
    Json(payload): Json<JavaRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    submit_java(state, JavaAction::Source, payload).await
}

async fn submit_java(
    state: AppState,
    action: JavaAction,
    payload: JavaRequest,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    if let Err(error) = java::validate(&payload) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        ));
    }
    let dry_run = payload.dry_run;
    submit_job(
        state,
        JobKind::Java {
            action,
            request: payload,
            dry_run,
        },
    )
}

#[derive(Deserialize)]
struct MavenPlanQuery {
    mirror: Option<String>,
    version: Option<String>,
    method: Option<String>,
    /// install / switch；switch 只生成写 settings.xml 的预览。
    action: Option<String>,
    network: Option<String>,
    manager: Option<String>,
}

fn maven_request_from_query(query: &MavenPlanQuery) -> MavenRequest {
    MavenRequest {
        plan: MavenPlan {
            mirror: query.mirror.clone(),
            version: query.version.clone(),
            method: query.method.clone(),
            action: query.action.clone(),
            network: query.network.clone(),
            manager: query.manager.clone(),
        },
        dry_run: true,
    }
}

async fn maven_plan(
    Query(query): Query<MavenPlanQuery>,
) -> Result<Json<maven::PlanInfo>, (StatusCode, Json<Value>)> {
    maven::plan(&maven_request_from_query(&query))
        .map(Json)
        .map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("{error:#}") })),
            )
        })
}

async fn maven_setup(
    State(state): State<AppState>,
    Json(payload): Json<MavenRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    submit_maven(state, MavenAction::Setup, payload).await
}

async fn maven_switch(
    State(state): State<AppState>,
    Json(payload): Json<MavenRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    submit_maven(state, MavenAction::Switch, payload).await
}

async fn submit_maven(
    state: AppState,
    action: MavenAction,
    payload: MavenRequest,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    if let Err(error) = maven::validate(&payload) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        ));
    }
    let dry_run = payload.dry_run;
    submit_job(
        state,
        JobKind::Maven {
            action,
            request: payload,
            dry_run,
        },
    )
}

async fn python_plan(
    Query(query): Query<PythonPlanQuery>,
) -> Result<Json<python::PlanInfo>, (StatusCode, Json<Value>)> {
    let manager = query
        .manager
        .as_deref()
        .unwrap_or_else(|| PackageManager::default_for_current_os().id());
    if PackageManager::parse_id(manager).is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "未知的包管理器" })),
        ));
    }
    let request = PythonRequest {
        plan: PythonPlan {
            manager: manager.to_string(),
            version_manager: query
                .version_manager
                .clone()
                .unwrap_or_else(|| "uv".to_string()),
            python_version: query
                .python_version
                .clone()
                .unwrap_or_else(|| "3.12".to_string()),
            mirror: query.mirror.clone(),
            install_method: query.install_method.clone(),
            network: query.network.clone(),
            skip_system: false,
        },
        dry_run: true,
    };
    python::plan(&request).map(Json).map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        )
    })
}

async fn python_setup(
    State(state): State<AppState>,
    Json(payload): Json<PythonRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    submit_python(state, PythonAction::Setup, payload).await
}

async fn python_version(
    State(state): State<AppState>,
    Json(payload): Json<PythonRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    submit_python(state, PythonAction::Version, payload).await
}

async fn python_source(
    State(state): State<AppState>,
    Json(payload): Json<PythonRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    submit_python(state, PythonAction::Source, payload).await
}

async fn submit_python(
    state: AppState,
    action: PythonAction,
    payload: PythonRequest,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    if let Err(error) = python::validate(&payload) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        ));
    }
    let dry_run = payload.dry_run;
    submit_job(
        state,
        JobKind::Python {
            action,
            request: payload,
            dry_run,
        },
    )
}

#[derive(Deserialize)]
struct BrewSourcePlanQuery {
    source: Option<String>,
}

async fn brew_source_plan(
    Query(query): Query<BrewSourcePlanQuery>,
) -> Result<Json<brew_source::PlanInfo>, (StatusCode, Json<Value>)> {
    let chosen = query.source.as_deref().ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "请先选择 Homebrew 源" })),
        )
    })?;
    let source = brew_source::BrewSource::parse(chosen).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("未知的 Homebrew 源：{chosen}") })),
        )
    })?;
    Ok(Json(brew_source::plan(source)))
}

async fn brew_source_apply(
    State(state): State<AppState>,
    Json(payload): Json<BrewSourceRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    if let Err(error) = brew_source::validate(&payload) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        ));
    }
    let dry_run = payload.dry_run;
    submit_job(
        state,
        JobKind::BrewSource {
            request: payload,
            dry_run,
        },
    )
}

async fn system_clt_plan() -> Json<system::CltPlan> {
    Json(system::clt_plan())
}

#[derive(Deserialize)]
struct CltInstallRequest {
    #[serde(default)]
    dry_run: bool,
}

async fn system_clt_install(
    State(state): State<AppState>,
    Json(payload): Json<CltInstallRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    if !cfg!(target_os = "macos") {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Command Line Tools 仅适用于 macOS" })),
        ));
    }
    let dry_run = payload.dry_run;
    submit_job(state, JobKind::SystemClt { dry_run })
}

async fn system_xcode_plan(
    Json(payload): Json<XcodeInstallRequest>,
) -> Result<Json<system::XcodePlan>, (StatusCode, Json<Value>)> {
    system::xcode_plan(&payload).map(Json).map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        )
    })
}

async fn system_xcode_install(
    State(state): State<AppState>,
    Json(payload): Json<XcodeInstallRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    if let Err(error) = system::validate_xcode_install(&payload) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        ));
    }
    let dry_run = payload.dry_run;
    submit_job(
        state,
        JobKind::SystemXcode {
            request: payload,
            dry_run,
        },
    )
}

async fn system_brew_plan(
    Json(payload): Json<BrewInstallRequest>,
) -> Result<Json<system::BrewPlan>, (StatusCode, Json<Value>)> {
    system::brew_plan(&payload).map(Json).map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        )
    })
}

async fn system_brew_install(
    State(state): State<AppState>,
    Json(payload): Json<BrewInstallRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    if let Err(error) = system::validate_brew_install(&payload) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        ));
    }
    let dry_run = payload.dry_run;
    submit_job(
        state,
        JobKind::SystemBrew {
            request: payload,
            dry_run,
        },
    )
}

async fn system_git_plan(
    Json(payload): Json<GitInstallRequest>,
) -> Result<Json<git::GitPlan>, (StatusCode, Json<Value>)> {
    git::plan(&payload).map(Json).map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        )
    })
}

async fn system_git_install(
    State(state): State<AppState>,
    Json(payload): Json<GitInstallRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    if let Err(error) = git::validate_install(&payload) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        ));
    }
    let dry_run = payload.dry_run;
    submit_job(
        state,
        JobKind::SystemGit {
            request: payload,
            dry_run,
        },
    )
}

async fn uninstall_status() -> Json<uninstall::StatusInfo> {
    Json(uninstall::status_info())
}

/// 查询可逐项卸载的 Homebrew 包与版本管理器内已装版本。
async fn uninstall_packages() -> Json<uninstall::PackageStatus> {
    Json(uninstall::package_status())
}

/// 单独重新检测主机终端与命令可达性，供页面「重新检测环境」按钮使用。
async fn uninstall_preflight() -> Json<uninstall::PreflightInfo> {
    Json(uninstall::environment_status())
}

async fn uninstall_plan(
    Json(payload): Json<UninstallRequest>,
) -> Result<Json<uninstall::UninstallPlan>, (StatusCode, Json<Value>)> {
    uninstall::plan(&payload).map(Json).map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        )
    })
}

async fn uninstall_execute(
    State(state): State<AppState>,
    Json(payload): Json<UninstallRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    if let Err(error) = uninstall::validate(&payload) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        ));
    }
    let dry_run = payload.dry_run;
    submit_job(
        state,
        JobKind::Uninstall {
            request: payload,
            dry_run,
        },
    )
}

async fn update_status() -> Json<update::StatusInfo> {
    Json(update::status_info())
}

/// 版本接口的查询参数：refresh=1 时跳过缓存，实时重新拉取全部版本。
#[derive(Debug, serde::Deserialize)]
pub struct VersionsQuery {
    #[serde(default)]
    refresh: Option<String>,
}

/// 拉取某语言的全部可安装版本（走国内镜像，带缓存）。
/// 带 ?refresh=1 时强制实时拉取并刷新缓存，供页面「刷新全部版本」按钮使用。
async fn language_versions(
    Path(language): Path<String>,
    Query(query): Query<VersionsQuery>,
) -> Json<versions::VersionList> {
    // 网络请求是同步阻塞的，放到阻塞线程池，避免卡住 tokio 的事件循环。
    let fallback_language = language.clone();
    let force = query
        .refresh
        .as_deref()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let list = tokio::task::spawn_blocking(move || {
        if force {
            versions::refresh(&language)
        } else {
            versions::versions(&language)
        }
    })
    .await
    .unwrap_or_else(|_| versions::fallback(&fallback_language));
    Json(list)
}

/// 探测所有下载源的可达性与延迟，供页面标记「被墙 / 失效」并推荐可用源。
async fn sources_check() -> Json<sources::HealthReport> {
    let report = tokio::task::spawn_blocking(sources::check_all)
        .await
        .unwrap_or_else(|_| sources::HealthReport {
            checked_at: 0,
            results: Vec::new(),
        });
    Json(report)
}

async fn update_plan(
    Json(payload): Json<UpdateRequest>,
) -> Result<Json<update::UpdatePlan>, (StatusCode, Json<Value>)> {
    update::plan(&payload).map(Json).map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        )
    })
}

async fn update_execute(
    State(state): State<AppState>,
    Json(payload): Json<UpdateRequest>,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    if let Err(error) = update::validate(&payload) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        ));
    }
    let dry_run = payload.dry_run;
    submit_job(
        state,
        JobKind::Update {
            request: payload,
            dry_run,
        },
    )
}

async fn submit_node(
    state: AppState,
    action: NodeAction,
    payload: NodeRequest,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    if let Err(error) = node::validate(&payload.plan) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("{error:#}") })),
        ));
    }

    submit_job(
        state,
        JobKind::Node {
            action,
            plan: payload.plan,
            dry_run: payload.dry_run,
        },
    )
}

fn submit_job(
    state: AppState,
    kind: JobKind,
) -> Result<Json<InstallAccepted>, (StatusCode, Json<Value>)> {
    if state
        .running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({ "error": "已有安装任务正在执行，请等待完成" })),
        ));
    }

    let id = format!("job-{}", state.next_id.fetch_add(1, Ordering::SeqCst) + 1);
    let title = match &kind {
        JobKind::Install {
            manager,
            tools_to_install,
            ..
        } => format!(
            "安装 {} · {}",
            manager.label(),
            tools_to_install
                .iter()
                .map(|tool| tool.display_name())
                .collect::<Vec<_>>()
                .join("、")
        ),
        JobKind::Node { action, plan, .. } => match action {
            NodeAction::Setup => format!(
                "Node 一键配置 · {} / {} / {}",
                plan.version_manager, plan.node_version, plan.registry
            ),
            NodeAction::Version => format!("切换 Node 版本 · {}", plan.node_version),
            NodeAction::Source => format!("切换 npm 源 · {}", plan.registry),
        },
        JobKind::Go {
            action, request, ..
        } => match action {
            GoAction::Setup => format!(
                "Go 一键配置 · {} / {} / {}",
                request.plan.version_manager,
                request.plan.go_version,
                request.plan.mirror.as_deref().unwrap_or("未选源")
            ),
            GoAction::Version => format!("切换 Go 版本 · {}", request.plan.go_version),
            GoAction::Source => format!(
                "切换 Go 下载源 · {}",
                request.plan.mirror.as_deref().unwrap_or("未选源")
            ),
        },
        JobKind::Java {
            action, request, ..
        } => match action {
            JavaAction::Setup => format!(
                "Java 一键配置 · {} / JDK {} / {}",
                request.plan.version_manager,
                request.plan.java_version,
                request.plan.mirror.as_deref().unwrap_or("未选源")
            ),
            JavaAction::Version => format!("切换 JDK 版本 · {}", request.plan.java_version),
            JavaAction::Source => format!(
                "切换 Java 下载源 · {}",
                request.plan.mirror.as_deref().unwrap_or("未选源")
            ),
        },
        JobKind::Python {
            action, request, ..
        } => match action {
            PythonAction::Setup => format!(
                "Python 一键配置 · {} / CPython {} / {}",
                request.plan.version_manager,
                request.plan.python_version,
                request.plan.mirror.as_deref().unwrap_or("未选源")
            ),
            PythonAction::Version => {
                format!("切换 Python 版本 · {}", request.plan.python_version)
            }
            PythonAction::Source => format!(
                "切换 Python 下载源 · {}",
                request.plan.mirror.as_deref().unwrap_or("未选源")
            ),
        },
        JobKind::Maven {
            action, request, ..
        } => match action {
            MavenAction::Setup => format!(
                "Maven {} · {} / {} / {}",
                if request.plan.action.as_deref() == Some("update") {
                    "更新"
                } else {
                    "安装"
                },
                request.plan.version.as_deref().unwrap_or("3.9.16"),
                request.plan.method.as_deref().unwrap_or("binary"),
                request.plan.mirror.as_deref().unwrap_or("未选源")
            ),
            MavenAction::Switch => format!(
                "切换 Maven 依赖镜像 · {}",
                request.plan.mirror.as_deref().unwrap_or("未选源")
            ),
        },
        JobKind::BrewSource { request, .. } => {
            format!("切换 Homebrew 源 · {}", request.source)
        }
        JobKind::SystemClt { .. } => "安装 Xcode Command Line Tools".to_string(),
        JobKind::SystemXcode { request, .. } => {
            format!("安装 Xcode {}（xip）", request.version)
        }
        JobKind::SystemBrew { request, .. } => {
            format!(
                "安装 Homebrew · {}镜像",
                request.source.as_deref().unwrap_or("未知")
            )
        }
        JobKind::SystemGit { request, .. } => {
            format!("安装 Git · {}", request.method)
        }
        JobKind::Uninstall { request, .. } => {
            format!("卸载 · {}", request.targets.join("、"))
        }
        JobKind::Update { request, .. } => {
            format!(
                "{} · {}",
                if request.dry_run {
                    "预览更新"
                } else {
                    "更新"
                },
                request.targets.join("、")
            )
        }
    };
    let job = Job {
        status: JobStatus::Running,
        logs: Vec::new(),
        error: None,
        title,
        created_at: now_secs(),
    };
    {
        let mut jobs = state.jobs.lock().unwrap();
        jobs.insert(id.clone(), job.clone());
    }
    persist_job(&id, &job);

    let job_id = id.clone();
    let job_state = state.clone();
    tokio::task::spawn_blocking(move || {
        run_job(job_state, job_id, kind);
    });

    Ok(Json(InstallAccepted {
        id,
        status: JobStatus::Running.as_str(),
    }))
}

fn run_job(state: AppState, id: String, kind: JobKind) {
    let dry_run = match &kind {
        JobKind::Install { dry_run, .. } => *dry_run,
        JobKind::Node { dry_run, .. } => *dry_run,
        JobKind::Go { dry_run, .. } => *dry_run,
        JobKind::Java { dry_run, .. } => *dry_run,
        JobKind::Python { dry_run, .. } => *dry_run,
        JobKind::Maven { dry_run, .. } => *dry_run,
        JobKind::BrewSource { dry_run, .. } => *dry_run,
        JobKind::SystemClt { dry_run } => *dry_run,
        JobKind::SystemXcode { dry_run, .. } => *dry_run,
        JobKind::SystemBrew { dry_run, .. } => *dry_run,
        JobKind::SystemGit { dry_run, .. } => *dry_run,
        JobKind::Uninstall { dry_run, .. } => *dry_run,
        JobKind::Update { dry_run, .. } => *dry_run,
    };
    utils::set_dry_run(dry_run);

    // 落盘节流：进度输出可能瞬间产生大量行，逐行写完整 JSON 会越写越慢。
    // 内存日志始终实时（前端轮询读内存），磁盘最多每 300ms 写一次，任务结束时兜底落盘。
    let last_persist = Arc::new(AtomicU64::new(0));
    let sink: LogSink = Arc::new({
        let state = state.clone();
        let id = id.clone();
        move |line: &str| {
            let mut jobs = state.jobs.lock().unwrap();
            if let Some(job) = jobs.get_mut(&id) {
                job.logs.push(line.to_string());
                let now_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|duration| duration.as_millis() as u64)
                    .unwrap_or(0);
                let previous = last_persist.load(Ordering::Relaxed);
                if now_ms.saturating_sub(previous) >= 300 {
                    persist_job(&id, job);
                    last_persist.store(now_ms, Ordering::Relaxed);
                }
            }
        }
    });
    utils::set_log_sink(Some(sink));

    let result = (|| -> Result<()> {
        match kind {
            JobKind::Install {
                manager,
                tools_to_install,
                java_version,
                skip_system,
                dry_run: _,
                brew_source: source_id,
            } => {
                tools::set_java_version(java_version);
                // Java 版本只在真的安装 Java 时写入日志，避免装 Rust / Go 时误导用户。
                let java_note = if tools_to_install.contains(&Tool::Java) {
                    format!(" / Java {java_version}")
                } else {
                    String::new()
                };
                utils::step(&format!(
                    "开始安装：平台 {} / 包管理器 {}{java_note}",
                    platform::current_os(),
                    manager.label()
                ));
                if manager == PackageManager::Brew {
                    // 只使用用户本次主动选择的源，缺少则直接失败，不推断默认值。
                    brew_source::use_selected(
                        source_id
                            .as_deref()
                            .ok_or_else(|| anyhow::anyhow!("未提供 Homebrew 源，已中止安装"))?,
                    )?;
                }
                if !skip_system {
                    platform::install_prerequisites(manager)?;
                } else {
                    utils::warn("已跳过系统前置依赖检查");
                }
                for tool in tools_to_install {
                    platform::install_tool(manager, tool)?;
                }
                utils::success("全部安装完成，若命令暂不可用请重新打开终端");
            }
            JobKind::Node {
                action,
                plan,
                dry_run: _,
            } => match action {
                NodeAction::Setup => node::setup(&plan)?,
                NodeAction::Version => node::switch_version(&plan)?,
                NodeAction::Source => node::switch_source(&plan)?,
            },
            JobKind::Go {
                action, request, ..
            } => match action {
                GoAction::Setup => go::setup(&request)?,
                GoAction::Version => go::switch_version(&request)?,
                GoAction::Source => go::switch_source(&request)?,
            },
            JobKind::Java {
                action, request, ..
            } => match action {
                JavaAction::Setup => java::setup(&request)?,
                JavaAction::Version => java::switch_version(&request)?,
                JavaAction::Source => java::switch_source(&request)?,
            },
            JobKind::Python {
                action, request, ..
            } => match action {
                PythonAction::Setup => python::setup(&request)?,
                PythonAction::Version => python::switch_version(&request)?,
                PythonAction::Source => python::switch_source(&request)?,
            },
            JobKind::Maven {
                action, request, ..
            } => match action {
                MavenAction::Setup => maven::setup(&request)?,
                MavenAction::Switch => maven::switch_source(&request)?,
            },
            JobKind::BrewSource {
                request,
                dry_run: _,
            } => brew_source::apply(&request)?,
            JobKind::SystemClt { dry_run: _ } => system::install_clt()?,
            JobKind::SystemXcode {
                request,
                dry_run: _,
            } => system::install_xcode(&request)?,
            JobKind::SystemBrew {
                request,
                dry_run: _,
            } => system::install_brew(&request)?,
            JobKind::SystemGit {
                request,
                dry_run: _,
            } => git::install(&request)?,
            JobKind::Uninstall {
                request,
                dry_run: _,
            } => uninstall::uninstall(&request)?,
            JobKind::Update {
                request,
                dry_run: _,
            } => update::update(&request)?,
        }
        Ok(())
    })();

    utils::set_log_sink(None);

    let mut jobs = state.jobs.lock().unwrap();
    if let Some(job) = jobs.get_mut(&id) {
        if job.status == JobStatus::Cancelled {
            // 取消接口已把任务标记为 cancelled；这里只补一条收尾日志，不能改写为失败/成功。
            job.logs.push("! 已取消，后续步骤未执行".to_string());
        } else {
            match result {
                Ok(()) => job.status = JobStatus::Succeeded,
                Err(error) => {
                    let message = format!("{error:#}");
                    job.logs.push(format!("✗ 执行失败：{message}"));
                    job.error = Some(message);
                    job.status = JobStatus::Failed;
                }
            }
        }
        persist_job(&id, job);
    }
    drop(jobs);
    utils::reset_cancel();
    state.running.store(false, Ordering::SeqCst);
}

async fn jobs_history(State(state): State<AppState>) -> Json<Vec<JobSummary>> {
    let jobs = state.jobs.lock().unwrap();
    let mut summaries: Vec<JobSummary> = jobs
        .iter()
        .map(|(id, job)| JobSummary {
            id: id.clone(),
            status: job.status.as_str(),
            title: job.title.clone(),
            created_at: job.created_at,
            log_count: job.logs.len(),
            error: job.error.clone(),
        })
        .collect();
    summaries.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    Json(summaries)
}

/// 删除单条历史日志：同时移除内存记录与磁盘文件。运行中的任务不允许删除（先取消）。
async fn delete_job(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<Value>)> {
    {
        let mut jobs = state.jobs.lock().unwrap();
        let Some(job) = jobs.get(&id) else {
            return Err((
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "任务不存在" })),
            ));
        };
        if job.status == JobStatus::Running {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({ "error": "任务正在运行，请先取消再删除" })),
            ));
        }
        jobs.remove(&id);
    }
    if let Ok(path) = job_file(&id) {
        let _ = fs::remove_file(path);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// 一键清空所有已结束的历史日志；运行中的任务保留（跳过）。
async fn delete_all_jobs(State(state): State<AppState>) -> Result<Json<Value>, StatusCode> {
    let mut removed = Vec::new();
    {
        let mut jobs = state.jobs.lock().unwrap();
        for (id, job) in jobs.iter() {
            if job.status != JobStatus::Running {
                removed.push(id.clone());
            }
        }
        for id in &removed {
            jobs.remove(id);
        }
    }
    for id in &removed {
        if let Ok(path) = job_file(id) {
            let _ = fs::remove_file(path);
        }
    }
    Ok(Json(json!({ "deleted": removed.len() })))
}

async fn job(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<JobResponse>, StatusCode> {
    let jobs = state.jobs.lock().unwrap();
    let job = jobs.get(&id).ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(JobResponse {
        id,
        status: job.status.as_str(),
        logs: job.logs.clone(),
        error: job.error.clone(),
        title: job.title.clone(),
        created_at: job.created_at,
    }))
}

/// 取消正在执行的任务：终止当前子进程，并阻止后续步骤继续。
/// 等待任务线程真正退出后再返回，避免用户立刻提交新任务时撞上 409。
async fn cancel_job(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<JobResponse>, (StatusCode, Json<Value>)> {
    {
        let mut jobs = state.jobs.lock().unwrap();
        let Some(job) = jobs.get_mut(&id) else {
            return Err((
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "任务不存在" })),
            ));
        };
        if job.status != JobStatus::Running {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({ "error": "该任务已结束，无法取消" })),
            ));
        }
        job.status = JobStatus::Cancelled;
        job.logs
            .push("! 用户取消执行，正在停止当前命令…".to_string());
        persist_job(&id, job);
    }

    utils::request_cancel();

    for _ in 0..50 {
        if !state.running.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let jobs = state.jobs.lock().unwrap();
    let Some(job) = jobs.get(&id) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "任务不存在" })),
        ));
    };
    Ok(Json(JobResponse {
        id,
        status: job.status.as_str(),
        logs: job.logs.clone(),
        error: job.error.clone(),
        title: job.title.clone(),
        created_at: job.created_at,
    }))
}

fn web_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web/dist")
}

fn asset_response(bytes: &[u8], path: &FsPath) -> Response {
    let mut headers = HeaderMap::new();
    let value = HeaderValue::from_static(content_type(path));
    headers.insert(header::CONTENT_TYPE, value);
    (StatusCode::OK, headers, Body::from(bytes.to_vec())).into_response()
}

/// 托管 Vue3 构建产物；非静态资源路径回退到 index.html（支持前端路由）。
///
/// 读取顺序：开发目录（改前端无需重编译）→ 编译期嵌入资源（独立分发）→ 404。
async fn static_files(uri: Uri) -> Response {
    let requested = uri.path().trim_start_matches('/');
    let safe = !requested.split('/').any(|part| part == "..");
    let rel = if safe && !requested.is_empty() {
        requested
    } else {
        "index.html"
    };

    // 1) 开发模式：磁盘优先，便于前端热更新。
    let dist = web_dir();
    let target = dist.join(rel);
    if target.is_file()
        && let Ok(bytes) = tokio::fs::read(&target).await
    {
        return asset_response(&bytes, &target);
    }

    // 2) 分发模式：从编译期嵌入的资源读取，不依赖任何外部目录。
    let key = format!("/{rel}");
    if let Some((_, bytes)) = embedded_assets::ASSETS
        .iter()
        .find(|(path, _)| *path == key)
    {
        return asset_response(bytes, FsPath::new(rel));
    }

    // 3) 前端路由回退到嵌入的 index.html。
    if rel != "index.html"
        && let Some((_, bytes)) = embedded_assets::ASSETS
            .iter()
            .find(|(path, _)| *path == "/index.html")
    {
        return asset_response(bytes, FsPath::new("index.html"));
    }

    (
        StatusCode::NOT_FOUND,
        "前端资源缺失：请在 web/ 目录执行 npm install && npm run build 后重新编译",
    )
        .into_response()
}

fn content_type(path: &FsPath) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
    {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        _ => "application/octet-stream",
    }
}
