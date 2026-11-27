#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/nocap.app"
export PATH="$HOME/.cargo/bin:$HOME/.bun/bin:$PATH"

echo "[1/3] Building web frontend..."
(cd "$ROOT/web" && bun run build)

echo "[2/3] Building Rust release binary..."
(cd "$ROOT" && cargo build --release)

echo "[3/3] Packaging nocap.app (native macOS Menu Bar + App Window)..."
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/web"

cp "$ROOT/target/release/token-radar" "$APP/Contents/Resources/token-radar"
cp -R "$ROOT/web/dist" "$APP/Contents/Resources/web/dist"
if [ -f "$ROOT/macos/AppIcon.icns" ]; then
  cp "$ROOT/macos/AppIcon.icns" "$APP/Contents/Resources/AppIcon.icns"
fi

swiftc \
  -O \
  -framework AppKit \
  -framework SwiftUI \
  -framework WebKit \
  "$ROOT/macos/TokenRadarApp.swift" \
  -o "$APP/Contents/MacOS/nocap"

cat > "$APP/Contents/Info.plist" << 'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>nocap</string>
  <key>CFBundleDisplayName</key>
  <string>nocap</string>
  <key>CFBundleIdentifier</key>
  <string>local.nocap.app</string>
  <key>CFBundleVersion</key>
  <string>1.0.0</string>
  <key>CFBundleShortVersionString</key>
  <string>1.0.0</string>
  <key>CFBundleExecutable</key>
  <string>nocap</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSAppTransportSecurity</key>
  <dict>
    <key>NSAllowsLocalNetworking</key>
    <true/>
  </dict>
</dict>
</plist>
EOF

codesign --force --deep --sign - "$APP" >/dev/null 2>&1 || true

echo "Done! Built: $APP"
