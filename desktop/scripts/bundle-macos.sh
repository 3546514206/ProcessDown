#!/usr/bin/env bash
# 把 desktop 二进制包成 macOS .app（Finder 双击启动，不经过终端）。
# 用法：先 cargo build --release，再 bash scripts/bundle-macos.sh；PROFILE=debug 可复用调试构建。
set -euo pipefail
cd "$(dirname "$0")/.."
PROFILE="${PROFILE:-release}"
BIN="target/$PROFILE/processdown"
if [ ! -x "$BIN" ]; then
  echo "找不到 $BIN，先运行 cargo build --$PROFILE" >&2
  exit 1
fi

APP="dist/ProcessDown.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/processdown-bin"
cp icons/icon.icns "$APP/Contents/Resources/AppIcon.icns"

# Finder 启动时 cwd 是 /，而配置与 run/ 都按 cwd 相对定位。
# 启动脚本把 cwd 切回仓库的 desktop/（.app 固定在 desktop/dist/ 下），再 exec 真二进制。
cat > "$APP/Contents/MacOS/ProcessDown" <<'LAUNCH'
#!/bin/bash
here="$(cd "$(dirname "$0")" && pwd)"
cd "$here/../../../.." || exit 1
exec "$here/processdown-bin" "$@"
LAUNCH
chmod +x "$APP/Contents/MacOS/ProcessDown"

cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>ProcessDown</string>
  <key>CFBundleDisplayName</key><string>ProcessDown</string>
  <key>CFBundleIdentifier</key><string>com.processdown.desktop</string>
  <key>CFBundleExecutable</key><string>ProcessDown</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
PLIST

codesign --force --deep --sign - "$APP" >/dev/null 2>&1 || true
echo "已生成 ${APP}（双击启动；依赖仓库位置，移动 .app 后启动脚本找不到 desktop/）"
