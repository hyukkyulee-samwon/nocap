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

cp "$ROOT/target/release/nocap" "$APP/Contents/Resources/nocap-server"
cp -R "$ROOT/web/dist" "$APP/Contents/Resources/web/dist"
if [ -f "$ROOT/macos/AppIcon.icns" ]; then
  cp "$ROOT/macos/AppIcon.icns" "$APP/Contents/Resources/AppIcon.icns"
fi

swiftc \
  -O \
  -framework AppKit \
  -framework SwiftUI \
  -framework UserNotifications \
  -framework WebKit \
  "$ROOT/macos/NocapApp.swift" \
  -o "$APP/Contents/MacOS/nocap"

APP_VERSION="$(awk -F'"' '/^version =/ {print $2; exit}' "$ROOT/Cargo.toml")"
APP_VERSION="${APP_VERSION:-1.0.0}"

cat > "$APP/Contents/Info.plist" << EOF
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
  <string>${APP_VERSION}</string>
  <key>CFBundleShortVersionString</key>
  <string>${APP_VERSION}</string>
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
  <key>NSAppleEventsUsageDescription</key>
  <string>nocap uses Apple Events to focus AI desktop apps and paste drafted prompts when you press Enter in Unified Sessions.</string>
  <key>NSAppTransportSecurity</key>
  <dict>
    <key>NSAllowsLocalNetworking</key>
    <true/>
  </dict>
</dict>
</plist>
EOF

# Sign with a stable local Apple Development identity if available so macOS Accessibility
# trust persists across rebuilds; fall back to ad-hoc signing otherwise.
SIGN_ID="${NOCAP_CODESIGN_ID:-}"
if [ -z "$SIGN_ID" ]; then
  SIGN_ID="$(security find-identity -v -p codesigning 2>/dev/null | awk '/Apple Development:/ {print $2; exit}')"
fi
if [ -n "$SIGN_ID" ]; then
  echo "Signing nocap.app with stable identity $SIGN_ID..."
  codesign --force --deep --sign "$SIGN_ID" "$APP" || codesign --force --deep --sign - "$APP" >/dev/null 2>&1 || true
else
  codesign --force --deep --sign - "$APP" >/dev/null 2>&1 || true
fi

echo "Done! Built: $APP"
