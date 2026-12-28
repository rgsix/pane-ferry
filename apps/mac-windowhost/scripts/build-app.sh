#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
if [ "$(uname -s)" != Darwin ]; then
  echo '此脚本必须在 macOS 上运行，需要 Xcode Command Line Tools。' >&2
  exit 1
fi
swift build -c release
BIN_DIR="$(swift build -c release --show-bin-path)"
APP="dist/PaneFerryWindowHost.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN_DIR/PaneFerryWindowHost" "$APP/Contents/MacOS/PaneFerryWindowHost"
cp ../../LICENSE "$APP/Contents/Resources/LICENSE"
cp ../launcher/src-tauri/icons/icon.png "$APP/Contents/Resources/PaneFerry.png"
cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>local.lanremoteapp.windowhost</string>
<key>CFBundleName</key><string>窗渡 PaneFerry WindowHost</string>
<key>CFBundleExecutable</key><string>PaneFerryWindowHost</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>0.2.0</string>
<key>CFBundleVersion</key><string>0.2.0</string>
<key>LSMinimumSystemVersion</key><string>12.0</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
SIGN_IDENTITY="${PANEFERRY_CODESIGN_IDENTITY:-}"
if [ -z "$SIGN_IDENTITY" ]; then
  if security find-identity -v -p codesigning 2>/dev/null | grep -Fq '"PaneFerry Local Dev"'; then
    SIGN_IDENTITY="PaneFerry Local Dev"
  else
    SIGN_IDENTITY="-"
  fi
fi
codesign --force --sign "$SIGN_IDENTITY" --identifier local.lanremoteapp.windowhost "$APP"
codesign --verify --deep --strict "$APP"
if [ "$SIGN_IDENTITY" = "-" ]; then
  printf '已生成 %s（本机临时签名开发包，未公证）。\n' "$APP"
else
  printf '已生成 %s（使用本机证书 %s 签名，未公证）。\n' "$APP" "$SIGN_IDENTITY"
fi
printf '通过启动器或带 --native-peer --native-state --native-helper --app 参数启动 Contents/MacOS/PaneFerryWindowHost。\n'
