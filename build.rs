//! 把 web/dist 的前端产物在编译期嵌入二进制。
//!
//! 这样打包后的可执行文件不依赖外部的 `web/dist` 目录，拿到任意机器都能独立提供页面。
//! 生成的文件放到 OUT_DIR，由 web.rs 通过 include! 引入。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn collect(dir: &Path, prefix: &str, out: &mut Vec<(String, String)>) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let key = if prefix.is_empty() {
            format!("/{name}")
        } else {
            format!("{prefix}/{name}")
        };
        if path.is_dir() {
            collect(&path, &key, out);
        } else if path.is_file() {
            out.push((key, path.to_string_lossy().to_string()));
        }
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let dist = manifest_dir.join("web").join("dist");

    // dist 变化时重新生成资源表（新增/改名字典也要重新构建）。
    println!("cargo:rerun-if-changed=web/dist");

    let mut assets = Vec::new();
    collect(&dist, "", &mut assets);
    assets.sort_by(|a, b| a.0.cmp(&b.0));

    let mut code = String::from("// 由 build.rs 自动生成，请勿手动修改\n");
    code.push_str("pub static ASSETS: &[(&str, &[u8])] = &[\n");
    for (key, path) in assets {
        let escaped_key = key.replace('\\', "\\\\").replace('"', "\\\"");
        let escaped_path = path.replace('\\', "\\\\").replace('"', "\\\"");
        code.push_str(&format!(
            "    (\"{escaped_key}\", include_bytes!(\"{escaped_path}\")),\n"
        ));
    }
    code.push_str("];\n");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let out_file = out_dir.join("embedded_assets.rs");
    fs::write(&out_file, code).expect("写入 embedded_assets.rs 失败");
}
