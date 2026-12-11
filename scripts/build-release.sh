#!/usr/bin/env bash
# 一键打包三个平台的独立可执行文件：
#   Windows x64          -> devkit-<版本>-windows-x64.zip
#   macOS Intel (x86_64) -> devkit-<版本>-macos-intel.tar.gz
#   macOS Apple Silicon  -> devkit-<版本>-macos-arm64.tar.gz
#
# 前端页面在编译期嵌入二进制，用户解压后无需 web/dist 目录即可运行。
#
# Windows 交叉编译工具链（二选一）：
#   A) cargo-zigbuild + zig（推荐，国内环境最稳）：
#        cargo install cargo-zigbuild
#        # 下载 zig 后设置 ZIG_PATH=/path/to/zig（或确保 zig 在 PATH 中）
#        ./scripts/build-release.sh
#   B) mingw-w64：brew install mingw-w64，或设置 MINGW_BIN=工具链/bin
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)"
OUT="$ROOT/dist-release"
STAGE="$OUT/.stage"

# 只清理本脚本的产物，保留 build-macos-app.sh 生成的 DevKit.app / dmg。
mkdir -p "$OUT"
rm -rf "$STAGE"
rm -f "$OUT"/devkit-*.zip "$OUT"/devkit-*.tar.gz "$OUT"/SHA256SUMS
mkdir -p "$STAGE/win" "$STAGE/intel" "$STAGE/arm64"

echo "==> [1/4] 构建前端（编译期嵌入二进制）"
(cd "$ROOT/web" && npm run build)

echo "==> [2/4] 检查编译目标"
for target in x86_64-pc-windows-gnu x86_64-apple-darwin aarch64-apple-darwin; do
  if ! rustup target list --installed | grep -qx "$target"; then
    echo "缺少编译目标 $target，请先执行：rustup target add $target" >&2
    exit 1
  fi
done

# 探测 Windows 工具链：优先 cargo-zigbuild，其次 mingw-w64。
WIN_MODE=""
if command -v cargo-zigbuild >/dev/null 2>&1; then
  if [ -n "${ZIG_PATH:-}" ] && [ -x "$ZIG_PATH" ]; then
    export PATH="$(dirname "$ZIG_PATH"):$PATH"
  fi
  if command -v zig >/dev/null 2>&1; then
    WIN_MODE="zigbuild"
  fi
fi
if [ -z "$WIN_MODE" ]; then
  if [ -n "${MINGW_BIN:-}" ] && [ -x "$MINGW_BIN/x86_64-w64-mingw32-gcc" ]; then
    export PATH="$MINGW_BIN:$PATH"
  fi
  if command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
    WIN_MODE="mingw"
  fi
fi
if [ -z "$WIN_MODE" ]; then
  echo "缺少 Windows 交叉编译工具链，可选方案：" >&2
  echo "  A) cargo install cargo-zigbuild，并确保 zig 可用（见脚本头部说明）" >&2
  echo "  B) brew install mingw-w64" >&2
  exit 1
fi
echo "Windows 工具链模式: $WIN_MODE"

write_readme() {
  local path="$1" launch="$2"
  cat > "$path" <<EOF
devkit v${VERSION} — 一键安装 / 卸载 / 更新开发环境

启动：
  ${launch}
  然后浏览器访问 http://localhost:8787/

说明：
  * Web 页面已嵌入可执行文件，无需额外文件，解压后直接运行。
  * 日志、版本列表缓存写在用户主目录下的 .devkit 文件夹。
  * 所有安装 / 卸载 / 更新默认处于预览模式（dry-run），
    只显示将要执行的命令，确认后才会真正改动系统。
  * 关闭服务：在运行窗口按 Ctrl+C。
EOF
}

echo "==> [3/4] 交叉编译三个平台"

echo "  - Windows x64 (x86_64-pc-windows-gnu, 模式 $WIN_MODE)"
if [ "$WIN_MODE" = "zigbuild" ]; then
  cargo zigbuild --release --target x86_64-pc-windows-gnu
else
  cargo build --release --target x86_64-pc-windows-gnu
fi
cp "$ROOT/target/x86_64-pc-windows-gnu/release/devkit.exe" "$STAGE/win/devkit.exe"
write_readme "$STAGE/win/README.txt" "devkit.exe --web --port 8787"

echo "  - macOS Intel (x86_64-apple-darwin)"
cargo build --release --target x86_64-apple-darwin
cp "$ROOT/target/x86_64-apple-darwin/release/devkit" "$STAGE/intel/devkit"
write_readme "$STAGE/intel/README.txt" "./devkit --web --port 8787"

echo "  - macOS Apple Silicon (aarch64-apple-darwin)"
cargo build --release --target aarch64-apple-darwin
cp "$ROOT/target/aarch64-apple-darwin/release/devkit" "$STAGE/arm64/devkit"
write_readme "$STAGE/arm64/README.txt" "./devkit --web --port 8787"

chmod +x "$STAGE/intel/devkit" "$STAGE/arm64/devkit"

echo "==> [4/4] 打包归档"
(
  cd "$STAGE/win"
  zip -q -r "$OUT/devkit-${VERSION}-windows-x64.zip" devkit.exe README.txt
)
(
  cd "$STAGE/intel"
  tar -czf "$OUT/devkit-${VERSION}-macos-intel.tar.gz" devkit README.txt
)
(
  cd "$STAGE/arm64"
  tar -czf "$OUT/devkit-${VERSION}-macos-arm64.tar.gz" devkit README.txt
)

(cd "$OUT" && shasum -a 256 *.zip *.tar.gz > SHA256SUMS)
rm -rf "$STAGE"

echo
echo "==> 打包完成，产物位于 $OUT"
ls -lh "$OUT"
