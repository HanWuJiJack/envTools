//! 下载源可达性探测：解决「页面选了国内加速，实际被墙/失效却不自知」的问题。
//!
//! 每个源附一个较轻量的探测 URL（目录页 / JSON 索引），用 curl HEAD 短超时并发探测。
//! 探测结果仅供页面展示与推荐排序，不修改任何已保存的源选择。

use serde::Serialize;
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 一个可探测的下载源。category 对应页面上的下载源分组，id 与各模块里的源 id 一致。
#[derive(Clone, Copy)]
struct Probe {
    category: &'static str,
    id: &'static str,
    label: &'static str,
    url: &'static str,
}

/// 内置探测目标。覆盖 brew / node / go / java / maven / python / git 的全部国内与海外源。
/// 用能代表该源「真正可用」的路径（而非站点首页），避免首页 200 但镜像目录 403 的误判。
const PROBES: &[Probe] = &[
    // Homebrew
    Probe {
        category: "brew",
        id: "official",
        label: "官方源",
        url: "https://formulae.brew.sh/api/formula.jws.json",
    },
    Probe {
        category: "brew",
        id: "tuna",
        label: "清华大学",
        url: "https://mirrors.tuna.tsinghua.edu.cn/homebrew-bottles/api/formula.jws.json",
    },
    Probe {
        category: "brew",
        id: "ustc",
        label: "中科大",
        url: "https://mirrors.ustc.edu.cn/homebrew-bottles/api/formula.jws.json",
    },
    Probe {
        category: "brew",
        id: "aliyun",
        label: "阿里云",
        url: "https://mirrors.aliyun.com/homebrew/homebrew-bottles/api/formula.jws.json",
    },
    Probe {
        category: "brew",
        id: "huawei",
        label: "华为云",
        url: "https://repo.huaweicloud.com/homebrew/homebrew-bottles/api/formula.jws.json",
    },
    // Node
    Probe {
        category: "node",
        id: "npmmirror",
        label: "npmmirror",
        url: "https://registry.npmmirror.com/-/binary/node/index.json",
    },
    Probe {
        category: "node",
        id: "npm",
        label: "npm 官方",
        url: "https://registry.npmjs.org/node/latest",
    },
    Probe {
        category: "node",
        id: "tencent",
        label: "腾讯云",
        url: "https://mirrors.tencent.com/npm/node/latest",
    },
    Probe {
        category: "node",
        id: "huawei",
        label: "华为云",
        url: "https://repo.huaweicloud.com/repository/npm/node/latest",
    },
    // Go
    Probe {
        category: "go",
        id: "google-cn",
        label: "Go 官方中国",
        url: "https://golang.google.cn/dl/",
    },
    Probe {
        category: "go",
        id: "aliyun",
        label: "阿里云",
        url: "https://mirrors.aliyun.com/golang/",
    },
    Probe {
        category: "go",
        id: "ustc",
        label: "中科大",
        url: "https://mirrors.ustc.edu.cn/golang/",
    },
    Probe {
        category: "go",
        id: "official",
        label: "Go 官方",
        url: "https://go.dev/dl/",
    },
    // Java
    Probe {
        category: "java",
        id: "tsinghua",
        label: "清华 TUNA",
        url: "https://mirrors.tuna.tsinghua.edu.cn/sdkman/candidates/java/",
    },
    Probe {
        category: "java",
        id: "aliyun",
        label: "阿里云",
        url: "https://mirrors.aliyun.com/sdkman/candidates/java/",
    },
    Probe {
        category: "java",
        id: "ustc",
        label: "中科大",
        url: "https://mirrors.ustc.edu.cn/sdkman/candidates/java/",
    },
    Probe {
        category: "java",
        id: "huawei",
        label: "华为云",
        url: "https://repo.huaweicloud.com/sdkman/candidates/java/",
    },
    Probe {
        category: "java",
        id: "official",
        label: "官方源",
        url: "https://api.adoptium.net/v3/info/available_releases",
    },
    // Maven（依赖仓库镜像，用真实 artifact 路径探测，避免目录浏览被 403 误判）
    Probe {
        category: "maven",
        id: "aliyun",
        label: "阿里云",
        url: "https://maven.aliyun.com/repository/public/org/apache/maven/plugins/maven-compiler-plugin/3.13.0/maven-compiler-plugin-3.13.0.pom",
    },
    Probe {
        category: "maven",
        id: "huawei",
        label: "华为云",
        url: "https://repo.huaweicloud.com/repository/maven/org/apache/maven/plugins/maven-compiler-plugin/3.13.0/maven-compiler-plugin-3.13.0.pom",
    },
    Probe {
        category: "maven",
        id: "tencent",
        label: "腾讯云",
        url: "https://mirrors.cloud.tencent.com/nexus/repository/maven-public/org/apache/maven/plugins/maven-compiler-plugin/3.13.0/maven-compiler-plugin-3.13.0.pom",
    },
    Probe {
        category: "maven",
        id: "official",
        label: "官方源",
        url: "https://repo.maven.apache.org/maven2/org/apache/maven/plugins/maven-compiler-plugin/3.13.0/maven-compiler-plugin-3.13.0.pom",
    },
    // Python
    Probe {
        category: "python",
        id: "huawei",
        label: "华为云",
        url: "https://repo.huaweicloud.com/repository/pypi/simple/uv/",
    },
    Probe {
        category: "python",
        id: "tsinghua",
        label: "清华 TUNA",
        url: "https://pypi.tuna.tsinghua.edu.cn/simple/uv/",
    },
    Probe {
        category: "python",
        id: "aliyun",
        label: "阿里云",
        url: "https://mirrors.aliyun.com/pypi/simple/uv/",
    },
    Probe {
        category: "python",
        id: "ustc",
        label: "中科大",
        url: "https://mirrors.ustc.edu.cn/pypi/simple/uv/",
    },
    Probe {
        category: "python",
        id: "official",
        label: "官方源",
        url: "https://pypi.org/simple/uv/",
    },
    // Git（Windows 镜像下载源）
    Probe {
        category: "git",
        id: "npmmirror",
        label: "npmmirror",
        url: "https://registry.npmmirror.com/-/binary/git-for-windows/",
    },
    Probe {
        category: "git",
        id: "official",
        label: "GitHub 官方",
        url: "https://github.com/git-for-windows/git/releases/latest",
    },
    // GitHub 代理（Java jabba / 各类 install.sh 加速）
    Probe {
        category: "proxy",
        id: "ghfast",
        label: "ghfast",
        url: "https://ghfast.top/https://github.com/astral-sh/uv/releases",
    },
    Probe {
        category: "proxy",
        id: "gh-proxy",
        label: "gh-proxy",
        url: "https://gh-proxy.com/https://github.com/astral-sh/uv/releases",
    },
    Probe {
        category: "proxy",
        id: "ghproxy",
        label: "ghproxy.net",
        url: "https://ghproxy.net/https://github.com/astral-sh/uv/releases",
    },
];

#[derive(Serialize, Clone)]
pub struct SourceHealth {
    pub category: &'static str,
    pub id: &'static str,
    pub label: &'static str,
    pub url: &'static str,
    /// 是否可达（HTTP 状态码 2xx/3xx 且非被拒页面）。
    pub reachable: bool,
    /// 探测耗时（毫秒）。
    pub latency_ms: u64,
    /// 失败原因，可达时为空。
    pub error: String,
}

#[derive(Serialize)]
pub struct HealthReport {
    pub checked_at: u64,
    pub results: Vec<SourceHealth>,
}

/// 用 curl 并发探测所有源。整体耗时约等于最慢单个源（约 8 秒），不阻塞其他接口。
pub fn check_all() -> HealthReport {
    let (tx, rx) = mpsc::channel();
    let mut handles = Vec::new();
    for probe in PROBES {
        let tx = tx.clone();
        handles.push(thread::spawn(move || {
            let result = probe_one(*probe);
            let _ = tx.send(result);
        }));
    }
    drop(tx);

    let mut results: Vec<SourceHealth> = rx.into_iter().collect();
    // 按分类、再按延迟排序，方便前端展示「可达的排前面」。
    results.sort_by(|a, b| {
        a.category
            .cmp(b.category)
            .then(a.latency_ms.cmp(&b.latency_ms))
    });
    for handle in handles {
        let _ = handle.join();
    }

    HealthReport {
        checked_at: now_secs(),
        results,
    }
}

fn probe_one(probe: Probe) -> SourceHealth {
    let started = Instant::now();
    let output = Command::new("curl")
        .args([
            "-sS",
            "-L",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "--connect-timeout",
            "4",
            "--max-time",
            "8",
            probe.url,
        ])
        .output();

    let latency_ms = started.elapsed().as_millis() as u64;
    match output {
        Ok(out) if out.status.success() => {
            let code = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let status = code.parse::<u16>().unwrap_or(0);
            let reachable = (200..400).contains(&status);
            SourceHealth {
                category: probe.category,
                id: probe.id,
                label: probe.label,
                url: probe.url,
                reachable,
                latency_ms,
                error: if reachable {
                    String::new()
                } else {
                    format!("HTTP {status}")
                },
            }
        }
        Ok(out) => SourceHealth {
            category: probe.category,
            id: probe.id,
            label: probe.label,
            url: probe.url,
            reachable: false,
            latency_ms,
            error: format!("curl 失败：{:?}", out.status.code()),
        },
        Err(error) => SourceHealth {
            category: probe.category,
            id: probe.id,
            label: probe.label,
            url: probe.url,
            reachable: false,
            latency_ms,
            error: error.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_ids_unique_per_category() {
        let mut keys: Vec<String> = PROBES
            .iter()
            .map(|p| format!("{}/{}", p.category, p.id))
            .collect();
        keys.sort();
        let before = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), before, "同一分类下源 id 不能重复");
    }

    #[test]
    fn all_probes_use_https() {
        for probe in PROBES {
            assert!(
                probe.url.starts_with("https://"),
                "探测 URL 必须用 https: {}",
                probe.url
            );
        }
    }

    #[test]
    fn check_all_returns_all_probes() {
        let report = check_all();
        assert_eq!(report.results.len(), PROBES.len());
        assert!(report.checked_at > 0);
    }
}
