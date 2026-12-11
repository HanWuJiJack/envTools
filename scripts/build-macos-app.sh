#!/usr/bin/env bash
# 打包成 macOS 桌面应用（.app + .dmg + .zip），双击即可启动，不需要用户安装 Rust / Node / cargo。
#
# 用法：
#   ./scripts/build-macos-app.sh                       # 构建本机架构（Intel 或 Apple Silicon）
#   TARGET=aarch64-apple-darwin ./scripts/build-macos-app.sh   # 指定目标架构（需先 rustup target add）
#   DEVKIT_PORT=8788 ./scripts/build-macos-app.sh      # 修改应用默认端口（运行时也可改）
#
# 说明：前端页面在编译期嵌入二进制，App 内部只有编译好的可执行文件与资源，
#       最终用户机器上无需 Rust、Node、cargo 或 web/dist 目录。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)"
OUT="$ROOT/dist-release"
TARGET="${TARGET:-$(rustc -vV | sed -n 's/^host: //p')}"
case "$TARGET" in
  aarch64-*) ARCH="arm64" ;;
  x86_64-*)  ARCH="intel" ;;
  *)         ARCH="$TARGET" ;;
esac
APP="$OUT/DevKit.app"
BIN="$ROOT/target/$TARGET/release/devkit"
DMG="$OUT/DevKit-${VERSION}-macos-${ARCH}.dmg"
ZIP="$OUT/DevKit-${VERSION}-macos-${ARCH}.zip"

mkdir -p "$OUT"

echo "==> [1/5] 构建前端（产物会嵌入二进制）"
(cd "$ROOT/web" && npm run build)

echo "==> [2/5] 编译发布版可执行文件（目标 ${TARGET}）"
if ! rustup target list --installed 2>/dev/null | grep -qx "$TARGET"; then
  echo "缺少编译目标 ${TARGET}，请先执行：rustup target add ${TARGET}" >&2
  exit 1
fi
cargo build --release --target "$TARGET"
test -x "$BIN" || { echo "编译产物不存在：$BIN" >&2; exit 1; }

echo "==> [3/5] 组装 DevKit.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/Resources/devkit"
chmod +x "$APP/Contents/Resources/devkit"

# 双击 App 后由启动脚本拉起服务并打开浏览器；所有 stdin 关闭，杜绝交互式确认挂起。
cat > "$APP/Contents/MacOS/DevKit" <<'LAUNCHER'
#!/bin/bash
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$ROOT/Resources/devkit"
PORT="${DEVKIT_PORT:-8787}"
URL="http://127.0.0.1:${PORT}/"

cleanup() {
  if [ -n "${SERVER_PID:-}" ]; then
    kill "$SERVER_PID" 2>/dev/null || true
  fi
}
trap cleanup EXIT INT TERM

"$BIN" --web --port "$PORT" </dev/null &
SERVER_PID=$!

for _ in $(seq 1 60); do
  if /usr/bin/curl -fsS -o /dev/null "$URL" 2>/dev/null; then
    /usr/bin/open "$URL"
    break
  fi
  if ! kill -0 "$SERVER_PID" 2>/dev/null; then
    break
  fi
  /bin/sleep 0.2
done

wait "$SERVER_PID"
LAUNCHER
chmod +x "$APP/Contents/MacOS/DevKit"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>DevKit</string>
  <key>CFBundleDisplayName</key><string>DevKit 环境管家</string>
  <key>CFBundleIdentifier</key><string>local.devkit.manager</string>
  <key>CFBundleExecutable</key><string>DevKit</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleIconFile</key><string>AppIcon.icns</string>
  <key>LSMinimumSystemVersion</key><string>10.15</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
printf 'APPL????' > "$APP/Contents/PkgInfo"

cat > "$APP/Contents/Resources/README.txt" <<README
DevKit v${VERSION} — 一键安装 / 更新 / 卸载开发环境

双击 DevKit.app 即可启动，浏览器会自动打开 http://localhost:8787/。
如需换端口：在终端执行 DEVKIT_PORT=8788 open /path/to/DevKit.app
停止服务：在 Dock 中退出 DevKit，或在终端执行 pkill -f 'DevKit.app/Contents/Resources/devkit'。

本 App 是编译好的独立程序：最终用户不需要安装 Rust、cargo、Node.js，
也不需要 web/dist 目录；页面已嵌入可执行文件。
安装 / 卸载 / 更新操作默认 dry-run，确认后才真正改动系统。

日志与缓存写在用户主目录下的 .devkit 文件夹。
README

echo "==> [4/5] 生成应用图标"
ICON_SRC="$OUT/.devkit-icon.png"
ICONSET="$OUT/.devkit.iconset"
python3 - "$ICON_SRC" <<'PYTHON'
import struct, sys, zlib

path = sys.argv[1]
size = 1024
rows = []
for y in range(size):
    row = bytearray()
    for x in range(size):
        # 圆角方形背景 + 渐变
        dx = min(x, size - 1 - x)
        dy = min(y, size - 1 - y)
        inside_square = True
        r = 210
        if dx < r and dy < r:
            inside_square = (r - dx) ** 2 + (r - dy) ** 2 <= r * r
        t = (x + y) / (2 * size)
        bg = (int(54 + 70 * t), int(102 + 30 * t), int(220 + 25 * t))
        # 白色 D 字母：竖笔 + 上下横 + 右侧圆弧
        stem = 285 <= x <= 385 and 250 <= y <= 774
        top = 285 <= x <= 590 and 250 <= y <= 350
        bottom = 285 <= x <= 590 and 674 <= y <= 774
        nx, ny = (x - 385) / 215, (y - 512) / 262
        curve = x >= 385 and nx * nx + ny * ny <= 1.0 and 250 <= y <= 774
        hollow = 385 < x < 490 and 350 < y < 674
        letter = (stem or top or bottom or curve) and not hollow
        if not inside_square:
            row += bytes((0, 0, 0, 0))
        elif letter:
            row += bytes((255, 255, 255, 255))
        else:
            row += bytes(bg) + b'\xff'
    rows.append(bytes(row))

def chunk(kind, data):
    return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data) & 0xffffffff)

raw = b''.join(b'\x00' + row for row in rows)
png = (b'\x89PNG\r\n\x1a\n'
       + chunk(b'IHDR', struct.pack('>IIBBBBB', size, size, 8, 6, 0, 0, 0))
       + chunk(b'IDAT', zlib.compress(raw, 9))
       + chunk(b'IEND', b''))
open(path, 'wb').write(png)
PYTHON

rm -rf "$ICONSET"
mkdir -p "$ICONSET"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$ICON_SRC" --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$ICON_SRC" --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
rm -rf "$ICONSET" "$ICON_SRC"

echo "==> [5/5] 生成 dmg / zip 与校验文件"
rm -f "$DMG" "$ZIP"
hdiutil create -volname "DevKit" -srcfolder "$APP" -ov -format UDZO "$DMG" >/dev/null
(cd "$OUT" && zip -qry "$(basename "$ZIP")" "$(basename "$APP")")
(cd "$OUT" && shasum -a 256 "$(basename "$DMG")" "$(basename "$ZIP")" > "DevKit-${VERSION}-macos-${ARCH}.SHA256SUMS")

echo
echo "==> 打包完成："
ls -lh "$DMG" "$ZIP" "$OUT/DevKit-${VERSION}-macos-${ARCH}.SHA256SUMS"
echo "==> App 目录：$APP"
