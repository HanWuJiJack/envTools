//! 各语言「可安装版本」目录：选择版本管理工具后，从此模块拉取该语言的全部可装版本。
//!
//! 全部走国内镜像 / 国内可直连接口，进程内缓存 + 本地磁盘缓存，失败时回退到内置版本表。
//! 数据源：
//! - Node：阿里云 npmmirror 的 Node 二进制目录（JSON 目录 API）。
//! - Go：阿里云 golang 镜像目录（fancyindex HTML，从文件名提取版本）。
//! - Python：阿里云 npmmirror 的 Python 源码目录（JSON 目录 API）。
//! - Java：Adoptium 官方 API（国内可直连），available_releases + 每个大版本的 GA 发行版。

use crate::utils;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

/// npmmirror 的 Node 二进制目录（与 node.rs 的下载镜像同源）。
const NODE_DIR: &str = "https://registry.npmmirror.com/-/binary/node/";
/// npmmirror 的 Python 源码目录。
const PYTHON_DIR: &str = "https://registry.npmmirror.com/-/binary/python/";
/// 阿里云 Go 镜像目录。
const GO_DIR: &str = "https://mirrors.aliyun.com/golang/";
/// Adoptium 版本 API（国内可直连）。
const ADOPTIUM_API: &str = "https://api.adoptium.net/v3";
/// 单个语言最多返回的版本数。页面已改为「大版本 → 小版本」两级选择，
/// 完整版本列表不会让下拉框过长，因此放开上限，保证所有版本线都能出现在大版本里。
const MAX_VERSIONS: usize = 2000;

/// 版本列表响应：version 是可直接传给安装命令的版本字符串，label 用于展示。
#[derive(Clone, Serialize, Deserialize)]
pub struct VersionItem {
    pub version: String,
    pub label: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct VersionList {
    pub language: String,
    pub versions: Vec<VersionItem>,
    /// 数据来源说明，便于在页面上标注「实时 / 缓存 / 内置」。
    pub source: String,
}

/// 进程内缓存：语言 -> 版本列表。只在前台拉取一次，避免重复网络请求。
static CACHE: OnceLock<Mutex<HashMap<String, VersionList>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<String, VersionList>> {
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_path(language: &str) -> Result<PathBuf> {
    Ok(utils::home_dir()?
        .join(".devkit")
        .join(format!("versions-{language}.json")))
}

fn fetch_bytes(url: &str, timeout: u32) -> Result<Vec<u8>> {
    let timeout = timeout.to_string();
    let output = Command::new("curl")
        .args([
            "-fsSL",
            "--connect-timeout",
            "5",
            "--max-time",
            &timeout,
            url,
        ])
        .output()
        .with_context(|| format!("调用 curl 失败：{url}"))?;
    if !output.status.success() {
        bail!("下载失败（curl 退出码 {:?}）：{url}", output.status.code());
    }
    Ok(output.stdout)
}

/// 通用版本号比较键：把 1.2.3 / v1.2.3 / 21.0.13+8 拆成数字数组，降序排序用。
fn version_key(value: &str) -> Vec<u64> {
    let cleaned = value
        .trim_start_matches('v')
        .split('+')
        .next()
        .unwrap_or(value);
    cleaned
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect()
}

fn sort_desc(mut versions: Vec<VersionItem>) -> Vec<VersionItem> {
    versions.sort_by_key(|a| std::cmp::Reverse(version_key(&a.version)));
    versions.dedup_by(|a, b| a.version == b.version);
    versions.truncate(MAX_VERSIONS);
    versions
}

/// 解析 npmmirror 目录 JSON，保留 name 形如 vX.Y.Z / X.Y.Z 的正式版目录。
fn parse_json_dir(bytes: &[u8], require_v: bool) -> Result<Vec<VersionItem>> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).context("版本目录不是合法 JSON")?;
    let items = value
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("版本目录顶层不是数组"))?;
    let mut versions = Vec::new();
    for item in items {
        let Some(name) = item["name"].as_str() else {
            continue;
        };
        let dir = name.trim_end_matches('/');
        let version = if require_v {
            match dir.strip_prefix('v') {
                Some(rest) if is_dotted_version(rest) => rest.to_string(),
                _ => continue,
            }
        } else if is_dotted_version(dir) {
            dir.to_string()
        } else {
            continue;
        };
        versions.push(VersionItem {
            label: version.clone(),
            version,
        });
    }
    Ok(versions)
}

fn is_dotted_version(value: &str) -> bool {
    is_dotted_version_max(value, 3)
}

/// JDK 发行号可能是四段（如 21.0.13.1），单独放宽段数上限。
fn is_dotted_version_max(value: &str, max_parts: usize) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    (2..=max_parts).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// 从 aliyun golang fancyindex HTML 的文件名里提取 goX.Y.Z，去重。
fn parse_go_dir(bytes: &[u8]) -> Result<Vec<VersionItem>> {
    let html = String::from_utf8_lossy(bytes);
    let mut versions = Vec::new();
    let bytes_str = html.as_bytes();
    let mut i = 0;
    while i + 2 < bytes_str.len() {
        if &bytes_str[i..i + 3] == b"go1" {
            let mut end = i + 3;
            while end < bytes_str.len()
                && (bytes_str[end].is_ascii_digit() || bytes_str[end] == b'.')
            {
                end += 1;
            }
            // end 可能停在文件名分隔符前的点上（如 go1.24.0.darwin），先去掉尾部点。
            let candidate = html[i..end].trim_end_matches('.');
            // 只接受 go1.数字.数字 或 go1.数字.数字.数字，排除 go1.24rc1 之类。
            if is_dotted_version(candidate.trim_start_matches("go")) {
                let version = candidate.trim_start_matches("go").to_string();
                versions.push(VersionItem {
                    label: version.clone(),
                    version,
                });
            }
            i = end;
        } else {
            i += 1;
        }
    }
    Ok(versions)
}

/// 从 Adoptium available_releases 解析大版本；再从每个大版本的 GA 发行版解析细版本。
fn parse_java_major(bytes: &[u8]) -> Result<Vec<u32>> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).context("Adoptium 版本目录不是合法 JSON")?;
    let releases = value["available_releases"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("available_releases 字段缺失"))?;
    let mut majors: Vec<u32> = releases
        .iter()
        .filter_map(|v| v.as_u64())
        .map(|v| v as u32)
        .collect();
    majors.sort_by(|a, b| b.cmp(a));
    Ok(majors)
}

/// 从 Adoptium feature_releases 响应里解析 release_name（形如 jdk-21.0.13.1+2）。
fn parse_java_patch(bytes: &[u8]) -> Vec<VersionItem> {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Vec::new();
    };
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    let mut versions = Vec::new();
    for item in items {
        let Some(name) = item["release_name"].as_str() else {
            continue;
        };
        let Some(rest) = name.strip_prefix("jdk-") else {
            continue;
        };
        let version = rest.split('+').next().unwrap_or(rest).to_string();
        if is_dotted_version_max(&version, 4) {
            versions.push(VersionItem {
                label: version.clone(),
                version,
            });
        }
    }
    versions
}

/// 内置的 Node 版本兜底（新到旧）。
const NODE_FALLBACK: &[&str] = &["24", "22", "20", "18", "16", "14", "12", "10"];
const GO_FALLBACK: &[&str] = &[
    "1.27", "1.26", "1.25", "1.24", "1.23", "1.22", "1.21", "1.20", "1.19", "1.18", "1.17",
];
const PYTHON_FALLBACK: &[&str] = &["3.14", "3.13", "3.12", "3.11", "3.10", "3.9", "3.8", "2.7"];
const JAVA_FALLBACK: &[&str] = &[
    "27", "25", "24", "23", "22", "21", "20", "19", "18", "17", "11", "8",
];

/// 内置版本列表（供任务异常时快速兜底）。
pub fn fallback(language: &str) -> VersionList {
    from_fallback(language)
}

fn from_fallback(language: &str) -> VersionList {
    let values: &[&str] = match language {
        "node" => NODE_FALLBACK,
        "go" => GO_FALLBACK,
        "python" => PYTHON_FALLBACK,
        "java" => JAVA_FALLBACK,
        _ => &[],
    };
    VersionList {
        language: language.to_string(),
        versions: values
            .iter()
            .map(|v| VersionItem {
                version: (*v).to_string(),
                label: (*v).to_string(),
            })
            .collect(),
        source: "内置版本表".to_string(),
    }
}

/// 从缓存文件读取（磁盘缓存）。
fn load_disk_cache(language: &str) -> Option<VersionList> {
    let path = cache_path(language).ok()?;
    let bytes = fs::read(&path).ok()?;
    let list: VersionList = serde_json::from_slice(&bytes).ok()?;
    if list.versions.is_empty() {
        return None;
    }
    Some(list)
}

fn save_disk_cache(language: &str, list: &VersionList) {
    if let Ok(path) = cache_path(language)
        && let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_ok()
        && let Ok(bytes) = serde_json::to_vec(list)
    {
        let _ = fs::write(path, bytes);
    }
}

fn fetch_node() -> Result<VersionList> {
    let bytes = fetch_bytes(NODE_DIR, 15)?;
    let versions = sort_desc(parse_json_dir(&bytes, true)?);
    if versions.is_empty() {
        bail!("Node 版本目录为空");
    }
    Ok(VersionList {
        language: "node".to_string(),
        versions,
        source: "npmmirror（实时）".to_string(),
    })
}

fn fetch_python() -> Result<VersionList> {
    let bytes = fetch_bytes(PYTHON_DIR, 15)?;
    let mut items = parse_json_dir(&bytes, false)?;
    // 只保留 Python 3（去掉 2.x），并按主版本聚合出 3.14 / 3.13 这样的大版本入口，
    // 同时保留三段精确版本，满足「所有版本可选」。
    items.retain(|item| version_key(&item.version).first().copied().unwrap_or(0) >= 3);
    let mut versions = sort_desc(items);
    // 追加大版本快捷项（如 3.12），去重时要放在精确版本之后不影响排序。
    let mut majors: Vec<String> = versions
        .iter()
        .filter_map(|item| {
            let parts: Vec<&str> = item.version.split('.').collect();
            if parts.len() >= 2 {
                Some(format!("{}.{}", parts[0], parts[1]))
            } else {
                None
            }
        })
        .collect();
    majors.sort_by_key(|a| std::cmp::Reverse(version_key(a)));
    majors.dedup();
    for major in majors {
        if !versions.iter().any(|v| v.version == major) {
            versions.push(VersionItem {
                version: major.clone(),
                label: major,
            });
        }
    }
    if versions.is_empty() {
        bail!("Python 版本目录为空");
    }
    Ok(VersionList {
        language: "python".to_string(),
        versions,
        source: "npmmirror（实时）".to_string(),
    })
}

fn fetch_go() -> Result<VersionList> {
    let bytes = fetch_bytes(GO_DIR, 20)?;
    let versions = sort_desc(parse_go_dir(&bytes)?);
    if versions.is_empty() {
        bail!("Go 版本目录为空");
    }
    Ok(VersionList {
        language: "go".to_string(),
        versions,
        source: "阿里云镜像（实时）".to_string(),
    })
}

fn fetch_java() -> Result<VersionList> {
    let bytes = fetch_bytes(&format!("{ADOPTIUM_API}/info/available_releases"), 12)?;
    let majors = parse_java_major(&bytes)?;
    if majors.is_empty() {
        bail!("Adoptium 大版本列表为空");
    }

    let mut versions: Vec<VersionItem> = Vec::new();
    // 为每个大版本拉取 GA 发行版的细版本。串行逐个请求要 ~60s，这里并发拉取。
    // 大版本本身也是合法选择（sdk install java 21-tem），先全部加入。
    for major in majors.iter().take(14) {
        versions.push(VersionItem {
            version: major.to_string(),
            label: major.to_string(),
        });
    }
    let targets: Vec<u32> = majors.into_iter().take(14).collect();
    let handles: Vec<_> = targets
        .into_iter()
        .map(|major| {
            std::thread::spawn(move || {
                let url = format!(
                    "{ADOPTIUM_API}/assets/feature_releases/{major}/ga?project=jdk&page_size=8"
                );
                fetch_bytes(&url, 10)
                    .map(|bytes| parse_java_patch(&bytes))
                    .unwrap_or_default()
            })
        })
        .collect();
    for handle in handles {
        if let Ok(items) = handle.join() {
            versions.extend(items);
        }
    }
    let versions = sort_desc(versions);
    if versions.is_empty() {
        bail!("Java 版本列表为空");
    }
    Ok(VersionList {
        language: "java".to_string(),
        versions,
        source: "Adoptium（实时）".to_string(),
    })
}

fn fetch_fresh(language: &str) -> Result<VersionList> {
    match language {
        "node" => fetch_node(),
        "go" => fetch_go(),
        "python" => fetch_python(),
        "java" => fetch_java(),
        _ => bail!("未知语言：{language}"),
    }
}

/// 从数据源实时拉取并写入内存 + 磁盘缓存；失败返回 None。
fn fetch_and_cache(language: &str) -> Option<VersionList> {
    match fetch_fresh(language) {
        Ok(list) => {
            save_disk_cache(language, &list);
            if let Ok(mut map) = cache().lock() {
                map.insert(language.to_string(), list.clone());
            }
            Some(list)
        }
        Err(error) => {
            utils::warn(&format!(
                "拉取 {language} 版本目录失败：{error:#}，尝试本地缓存"
            ));
            None
        }
    }
}

/// 获取版本列表：进程缓存 -> 实时拉取 -> 磁盘缓存 -> 内置兜底。
pub fn versions(language: &str) -> VersionList {
    let language = language.trim().to_lowercase();
    if !matches!(language.as_str(), "node" | "go" | "python" | "java") {
        return from_fallback(&language);
    }

    // 1. 进程内缓存
    if let Ok(map) = cache().lock()
        && let Some(list) = map.get(&language)
    {
        return list.clone();
    }

    // 2. 实时拉取；成功则写缓存（内存 + 磁盘）
    if let Some(list) = fetch_and_cache(&language) {
        return list;
    }

    // 3. 磁盘缓存
    if let Some(list) = load_disk_cache(&language) {
        if let Ok(mut map) = cache().lock() {
            map.insert(language.clone(), list.clone());
        }
        return list;
    }

    // 4. 内置兜底
    from_fallback(&language)
}

/// 强制刷新：跳过进程与磁盘缓存，实时拉取并覆盖缓存。
/// 数据源失败时回退到已有的磁盘缓存或内置兜底，不让页面拿到空列表。
pub fn refresh(language: &str) -> VersionList {
    let language = language.trim().to_lowercase();
    if !matches!(language.as_str(), "node" | "go" | "python" | "java") {
        return from_fallback(&language);
    }

    if let Some(list) = fetch_and_cache(&language) {
        return list;
    }
    if let Some(list) = load_disk_cache(&language) {
        return list;
    }
    from_fallback(&language)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_node_dir_filters_official_versions() {
        let payload = br#"[{"name":"v22.14.0/","type":"dir"},{"name":"index.json"},{"name":"v24.0.0/"},{"name":"latest-carbon/"}]"#;
        let items = parse_json_dir(payload, true).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].version, "22.14.0");
        assert_eq!(items[1].version, "24.0.0");
    }

    #[test]
    fn parse_python_dir_keeps_three_part_versions() {
        let payload = br#"[{"name":"3.12.9/","type":"dir"},{"name":"2.7.18/"},{"name":"3.13/"},{"name":"3.11.0/"}]"#;
        let items = parse_json_dir(payload, false).unwrap();
        assert_eq!(items.len(), 4);
    }

    #[test]
    fn parse_go_dir_extracts_versions_from_filenames() {
        let html = br#"<a href="go1.24.0.darwin-amd64.tar.gz">go1.24.0</a><a href="go1.23.9.linux-amd64.tar.gz">x</a><a href="go1.24rc1.tar.gz">rc</a>"#;
        let items = parse_go_dir(html).unwrap();
        let values: Vec<&str> = items.iter().map(|i| i.version.as_str()).collect();
        assert!(values.contains(&"1.24.0"));
        assert!(values.contains(&"1.23.9"));
        assert!(!values.iter().any(|v| v.contains("rc")));
    }

    #[test]
    fn parse_java_major_reads_available_releases() {
        let payload = br#"{"available_releases":[8,11,17,21,25],"most_recent_lts":25}"#;
        let majors = parse_java_major(payload).unwrap();
        assert_eq!(majors, vec![25, 21, 17, 11, 8]);
    }

    #[test]
    fn parse_java_patch_reads_release_name() {
        let payload = br#"[{"release_name":"jdk-21.0.13.1+2"},{"release_name":"jdk-17.0.16+8"}]"#;
        let items = parse_java_patch(payload);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].version, "21.0.13.1");
    }

    #[test]
    fn version_key_sorts_numerically_not_lexically() {
        let mut values = vec!["1.9.0", "1.10.0", "1.2.5"];
        values.sort_by_key(|a| std::cmp::Reverse(version_key(a)));
        assert_eq!(values, vec!["1.10.0", "1.9.0", "1.2.5"]);
    }

    #[test]
    fn sort_desc_keeps_all_major_lines_for_two_level_ui() {
        let items: Vec<VersionItem> = (0..100)
            .map(|patch| VersionItem {
                version: format!("1.{patch}.0"),
                label: format!("1.{patch}.0"),
            })
            .collect();
        let sorted = sort_desc(items);
        assert_eq!(sorted.len(), 100);
        assert_eq!(sorted[0].version, "1.99.0");
        assert_eq!(sorted[99].version, "1.0.0");
    }

    #[test]
    fn fallback_lists_are_non_empty() {
        for language in ["node", "go", "python", "java"] {
            assert!(!from_fallback(language).versions.is_empty(), "{language}");
        }
    }
}
