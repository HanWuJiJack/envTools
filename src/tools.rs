use clap::ValueEnum;
use std::sync::atomic::{AtomicU32, Ordering};

/// 默认 Java（Temurin JDK）版本：目前企业中最广泛使用的 LTS。
pub const DEFAULT_JAVA_VERSION: u32 = 21;
static JAVA_VERSION: AtomicU32 = AtomicU32::new(DEFAULT_JAVA_VERSION);

pub fn set_java_version(version: u32) {
    JAVA_VERSION.store(version, Ordering::Relaxed);
}

pub fn java_version() -> u32 {
    JAVA_VERSION.load(Ordering::Relaxed)
}

/// 支持一键安装的开发语言 / 运行时。
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Tool {
    Go,
    Java,
    Node,
    Python,
    Rust,
}

impl Tool {
    pub const ALL: [Tool; 5] = [Tool::Go, Tool::Java, Tool::Node, Tool::Python, Tool::Rust];

    pub fn display_name(self) -> &'static str {
        match self {
            Tool::Go => "Go",
            Tool::Java => "Java (Eclipse Temurin JDK)",
            Tool::Node => "Node.js",
            Tool::Python => "Python",
            Tool::Rust => "Rust (rustup)",
        }
    }

    /// 便于展示的短名，例如 `go`、`java`。
    pub fn short_name(self) -> &'static str {
        match self {
            Tool::Go => "go",
            Tool::Java => "java",
            Tool::Node => "node",
            Tool::Python => "python",
            Tool::Rust => "rust",
        }
    }
}
